//! Kitten TTS 2 Mini: sounds and a style in, a waveform out. The model file is one graph. It is cut into
//! the four parts below, so that Cay can set how long, how high and how loud each sound is before the
//! waveform is made, and so that the parts tract can't run at any length are done here instead.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use tract_linalg::multithread::{Executor, set_default_executor};
use tract_onnx::pb::type_proto::{Tensor as TensorShape, Value};
use tract_onnx::pb::{self, GraphProto, TensorProto, TypeProto, ValueInfoProto};
use tract_onnx::prelude::*;
use tract_onnx::tract_hir::internal::*;

use super::VoiceError;
use super::tone::{self, Tone};

pub const MODEL: &str = "kitten_tts_2_mini.onnx";

/// One style: how the speaker sounds, then how they speak.
pub const STYLE: usize = 256;
pub const TIMBRE: usize = 128;
/// The longest input the model takes, in sounds.
pub const MAX_IDS: usize = 510;
/// Samples in one frame of 25 ms, at 24 kHz.
pub const FRAME: usize = 600;

/// Lengths are rounded up to this many frames, so that lines of about one length share the parts made for it
/// (est.).
const STEP: usize = 8;

/// Weights under this many bytes are copied to each part that needs them.
const SHARED: usize = 64 * 1024;

/// The names of the graph's own values where it is cut.
const IDS: &str = "input_ids";
const DURATIONS: &str = "/Div_3_output_0";
const WORDS: &str = "/Concat_4_output_0";
const SOUNDS: &str = "/Transpose_2_output_0";
const WORDS_LONG: &str = "/Gather_6_output_0";
const WORDS_TURNED: &str = "/Transpose_4_output_0";
const PITCH: &str = "/Gather_19_output_0";
const LOUDNESS: &str = "/Gather_20_output_0";
const PITCH_IN: &str = "/F0_conv/Conv_output_0";
const LOUDNESS_IN: &str = "/N_conv/Conv_output_0";
const SOUNDS_LONG: &str = "/Gather_21_output_0";
const TONE: &str = "/Concat_11_output_0";
const COARSE: &str = "/ups.1/ConvTranspose_output_0";
const COARSE_IN: &str = "/Pad_1_output_0";
const SPECTRUM: &str = "/conv_post/Conv_output_0";

type Plan = Arc<TypedRunnableModel>;

/// How long, how high (Hz, 0 where there is no voice) and how loud: one duration in frames for each sound,
/// and two pitches and two loudnesses for each frame.
pub struct Delivery {
    pub frames: Vec<usize>,
    pub pitch: Vec<f32>,
    pub loudness: Vec<f32>,
    sounds: Tensor,
}

pub struct Model {
    words: Plan,
    delivery: Plan,
    body: TypedModel,
    tail: TypedModel,
    pitch_in: Taps,
    loudness_in: Taps,
    tone: Tone,
    /// By length in frames, the latest last.
    ready: Option<(usize, Plan, Plan)>,
}

/// A convolution over one row, three wide, that keeps every second result.
struct Taps {
    weights: [f32; 3],
    bias: f32,
}

impl Taps {
    fn read(all: &Weights, name: &str) -> Result<Taps, VoiceError> {
        let weights = all.floats(&format!("m.decoder.{name}.weight"))?;
        let bias = all.floats(&format!("m.decoder.{name}.bias"))?;
        Ok(Taps {
            weights: weights.try_into().map_err(|_| VoiceError::Model)?,
            bias: *bias.first().ok_or(VoiceError::Model)?,
        })
    }

    fn halve(&self, row: &[f32]) -> Vec<f32> {
        let at = |i: isize| usize::try_from(i).ok().and_then(|i| row.get(i)).copied();
        let one = |i: usize| {
            let near = (0..3).map(|k| at(2 * i as isize + k - 1).unwrap_or(0.0));
            let sum: f32 = near.zip(self.weights).map(|(x, w)| x * w).sum();
            sum + self.bias
        };
        (0..row.len() / 2).map(one).collect()
    }
}

/// The graph's stored numbers, by name.
pub struct Weights(HashMap<String, TensorProto>);

impl Weights {
    pub fn floats(&self, name: &str) -> Result<Vec<f32>, VoiceError> {
        self.0.get(name).map(floats).ok_or(VoiceError::Model)
    }
}

fn floats(t: &TensorProto) -> Vec<f32> {
    if t.raw_data.is_empty() {
        return t.float_data.clone();
    }
    let (numbers, _) = t.raw_data.as_chunks::<4>();
    numbers.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

/// Weights are stored as bytes and scales. tract would work them out one node at a time, in seconds.
fn unpack(graph: &mut GraphProto) -> Result<Weights, VoiceError> {
    let stored = graph.initializer.drain(..);
    let mut all: HashMap<String, TensorProto> = stored.map(|t| (t.name.clone(), t)).collect();
    let mut kept = Vec::with_capacity(graph.node.len());
    for node in graph.node.drain(..) {
        if node.op_type != "DequantizeLinear" {
            kept.push(node);
            continue;
        }
        let [bytes, scale, ..] = &node.input[..] else {
            return Err(VoiceError::Model);
        };
        // Its bytes are not needed again.
        let (Some(x), Some(scale)) = (all.remove(bytes), all.get(scale).map(floats)) else {
            return Err(VoiceError::Model);
        };
        let axis = node.attribute.iter().find(|a| a.name == "axis");
        let axis = axis.map_or(1, |a| a.i as usize);
        let rest = x.dims.get(axis + 1..).unwrap_or_default();
        let inner = rest.iter().product::<i64>() as usize;
        if scale.is_empty() || inner == 0 {
            return Err(VoiceError::Model);
        }
        let mut raw = Vec::with_capacity(x.raw_data.len() * 4);
        for (bytes, scale) in x.raw_data.chunks(inner).zip(scale.iter().cycle()) {
            let whole = bytes.iter().map(|b| f32::from(*b as i8) * scale);
            raw.extend(whole.flat_map(f32::to_le_bytes));
        }
        let whole = TensorProto {
            name: node.output[0].clone(),
            dims: x.dims.clone(),
            data_type: 1,
            raw_data: raw,
            ..TensorProto::default()
        };
        all.insert(whole.name.clone(), whole);
    }
    graph.node = kept;
    Ok(Weights(all))
}

/// One side of an input: a number, or so many times the open length and a bit more.
#[derive(Clone, Copy)]
struct Side(usize, usize);

const ONE: Side = Side(0, 1);
const N: Side = Side(1, 0);

type Input<'a> = (&'a str, &'a [Side]);

const STYLED: Input = ("style", &[ONE, Side(0, STYLE)]);

/// The part of the graph between these values. It takes its weights out of `weights`, since a copy of them
/// all would fill hundreds of megabytes; the small ones may be needed by another part too.
fn cut(
    whole: &pb::ModelProto,
    weights: &mut Weights,
    inputs: &[Input],
    outputs: &[&str],
) -> TractResult<pb::ModelProto> {
    let graph = whole.graph.as_ref().context("no graph")?;
    let given = |name: &str| inputs.iter().any(|(n, _)| *n == name);
    let mut needed: HashSet<&str> = outputs.iter().copied().collect();
    let mut nodes = Vec::new();
    for node in graph.node.iter().rev() {
        if node
            .output
            .iter()
            .any(|o| needed.contains(&**o) && !given(o))
        {
            needed.extend(node.input.iter().map(String::as_str));
            nodes.push(node.clone());
        }
    }
    nodes.reverse();
    let kind = |name: &str| if name == IDS { 7 } else { 1 };
    let value = |name: &str| ValueInfoProto {
        name: name.to_owned(),
        r#type: Some(TypeProto {
            denotation: String::new(),
            value: Some(Value::TensorType(TensorShape {
                elem_type: kind(name),
                shape: None,
            })),
        }),
        ..ValueInfoProto::default()
    };
    let mut stored = Vec::new();
    for name in &needed {
        match weights.0.get(*name) {
            Some(t) if t.raw_data.len() < SHARED => stored.push(t.clone()),
            Some(_) => stored.extend(weights.0.remove(*name)),
            None => {}
        }
    }
    Ok(pb::ModelProto {
        ir_version: whole.ir_version,
        opset_import: whole.opset_import.clone(),
        graph: Some(GraphProto {
            node: nodes,
            initializer: stored,
            input: inputs.iter().map(|(n, _)| value(n)).collect(),
            output: outputs.iter().map(|n| value(n)).collect(),
            ..GraphProto::default()
        }),
        ..pb::ModelProto::default()
    })
}

/// A part ready to be prepared for a length.
fn typed(part: pb::ModelProto, inputs: &[Input]) -> TractResult<TypedModel> {
    let mut model = tract_onnx::onnx().parse(&part, None)?.model;
    drop(part);
    let n = TDim::from(model.symbols.sym(LENGTH));
    for (i, (name, sides)) in inputs.iter().enumerate() {
        let shape: TVec<TDim> = sides
            .iter()
            .map(|s| n.clone() * s.0 + TDim::from(s.1))
            .collect();
        let fact = if *name == IDS {
            i64::fact(shape)
        } else {
            f32::fact(shape)
        };
        model.set_input_fact(i, fact.into())?;
    }
    model.into_typed()?.into_decluttered()
}

fn runnable(model: TypedModel) -> TractResult<Plan> {
    model.into_optimized()?.into_runnable()
}

/// The length every part leaves open.
const LENGTH: &str = "N";

fn open(model: &TypedModel, n: usize) -> TractResult<Plan> {
    let length = model.symbols.sym(LENGTH);
    runnable(model.set_symbols(&HashMap::from([(length, n.to_dim())]))?)
}

fn row(values: Vec<f32>, shape: &[usize]) -> TractResult<TValue> {
    Ok(tensor1(&values).into_shape(shape)?.into())
}

/// Each column of `[.., rows, columns]`, or each row when `rows_last`, as many times as its sound has frames.
fn stretch(x: &Tensor, frames: &[usize], rows_last: bool) -> TractResult<Tensor> {
    let x = x.to_plain_array_view::<f32>()?;
    let long: usize = frames.iter().sum();
    let (depth, sounds) = if rows_last {
        (x.shape()[2], x.shape()[1])
    } else {
        (x.shape()[1], x.shape()[2])
    };
    ensure!(sounds == frames.len());
    let mut out = Vec::with_capacity(depth * long);
    for d in 0..depth {
        for (s, n) in frames.iter().enumerate() {
            let v = if rows_last {
                x[[0, s, d]]
            } else {
                x[[0, d, s]]
            };
            out.extend(std::iter::repeat_n(v, *n));
        }
    }
    tensor1(&out).into_shape(&[1, depth, long])
}

impl Model {
    /// Loads the model from `dir`, to run on this many threads.
    pub fn load(dir: &Path, threads: usize) -> Result<Model, VoiceError> {
        if threads > 1 {
            set_default_executor(Executor::multithread(threads));
        }
        let onnx = tract_onnx::onnx();
        let mut whole = onnx
            .proto_model_for_path(dir.join(MODEL))
            .map_err(|_| VoiceError::Read)?;
        let graph = whole.graph.as_mut().ok_or(VoiceError::Model)?;
        let mut weights = unpack(graph)?;
        for node in &mut graph.node {
            // One column of the padding is never read, and without it every length divides evenly.
            if node.name == "/noise_convs.0/Conv" {
                let pads = node.attribute.iter_mut().filter(|a| a.name == "pads");
                pads.for_each(|a| a.ints = vec![3, 2]);
            }
        }
        Self::parts(&whole, &mut weights).map_err(|_| VoiceError::Model)
    }

    fn parts(whole: &pb::ModelProto, weights: &mut Weights) -> TractResult<Model> {
        const ROWS: Side = Side(0, tone::ROWS);
        let missing = |_| format_err!("a weight is missing");
        let pitch_in = Taps::read(weights, "F0_conv").map_err(missing)?;
        let loudness_in = Taps::read(weights, "N_conv").map_err(missing)?;
        let tone = Tone::read(weights).map_err(missing)?;
        // Each part takes about a second, so all are made at once.
        let (words, delivery, body, tail) = std::thread::scope(|s| {
            let mut part = |inputs: &'static [Input], outputs: &'static [&str]| {
                let part = cut(whole, weights, inputs, outputs);
                s.spawn(move || typed(part?, inputs))
            };
            let words = part(
                &[(IDS, &[ONE, N]), STYLED, ("speed", &[ONE])],
                &[DURATIONS, WORDS, SOUNDS],
            );
            let delivery = part(
                &[
                    STYLED,
                    (WORDS_LONG, &[ONE, Side(0, 640), N]),
                    (WORDS_TURNED, &[ONE, N, Side(0, 640)]),
                ],
                &[PITCH, LOUDNESS],
            );
            let body = part(
                &[
                    STYLED,
                    (PITCH_IN, &[ONE, ONE, N]),
                    (LOUDNESS_IN, &[ONE, ONE, N]),
                    (SOUNDS_LONG, &[ONE, Side(0, 512), N]),
                    (TONE, &[ONE, ROWS, Side(120, 1)]),
                ],
                &[COARSE],
            );
            let tail = part(
                &[
                    STYLED,
                    (COARSE_IN, &[ONE, Side(0, 128), N]),
                    (TONE, &[ONE, ROWS, N]),
                ],
                &[SPECTRUM],
            );
            (words.join(), delivery.join(), body.join(), tail.join())
        });
        let made = |part: std::thread::Result<TractResult<TypedModel>>| {
            part.unwrap_or_else(|_| bail!("a thread failed"))
        };
        let (words, delivery) = (made(words)?, made(delivery)?);
        Ok(Model {
            words: runnable(words)?,
            delivery: runnable(delivery)?,
            body: made(body)?,
            tail: made(tail)?,
            pitch_in,
            loudness_in,
            tone,
            ready: None,
        })
    }

    /// How the model itself would say these sounds, `faster` than usual.
    pub fn deliver(&self, ids: &[i64], style: &[f32], faster: f32) -> Result<Delivery, VoiceError> {
        self.try_deliver(ids, style, faster)
            .map_err(|_| VoiceError::Run)
    }

    fn try_deliver(&self, ids: &[i64], style: &[f32], faster: f32) -> TractResult<Delivery> {
        let style = row(style.to_vec(), &[1, STYLE])?;
        let input = tensor1(ids).into_shape(&[1, ids.len()])?;
        let speed = tensor1(&[faster]);
        let out = self
            .words
            .run(tvec![input.into(), style.clone(), speed.into()])?;
        let lengths = out[0].to_plain_array_view::<f32>()?;
        let mut frames: Vec<usize> = lengths
            .iter()
            .map(|d| d.round_ties_even().max(1.0) as usize)
            .collect();
        // The last one is silence, and is cut off again.
        let long: usize = frames.iter().sum();
        if let Some(last) = frames.last_mut() {
            *last += long.next_multiple_of(STEP) - long;
        }
        let words = stretch(&out[1], &frames, true)?;
        let sounds = stretch(&out[2], &frames, false)?;
        let turned = words.clone().permute_axes(&[0, 2, 1])?;
        let out = self
            .delivery
            .run(tvec![style, words.into(), turned.into()])?;
        let all = |t: &TValue| -> TractResult<Vec<f32>> {
            Ok(t.to_plain_array_view::<f32>()?.iter().copied().collect())
        };
        Ok(Delivery {
            frames,
            pitch: all(&out[0])?,
            loudness: all(&out[1])?,
            sounds,
        })
    }

    /// The waveform, 24 kHz, of the sounds said this way, or `None` once `wanted` says no. It is asked
    /// between the slow steps.
    pub fn sound(
        &mut self,
        d: &Delivery,
        style: &[f32],
        wanted: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Vec<f32>>, VoiceError> {
        self.try_sound(d, style, wanted)
            .map_err(|_| VoiceError::Run)
    }

    fn try_sound(
        &mut self,
        d: &Delivery,
        style: &[f32],
        wanted: &mut dyn FnMut() -> bool,
    ) -> TractResult<Option<Vec<f32>>> {
        if !wanted() {
            return Ok(None);
        }
        let frames: usize = d.frames.iter().sum();
        let (body, tail) = self.for_length(frames)?;
        if !wanted() {
            return Ok(None);
        }
        let style = row(style.to_vec(), &[1, STYLE])?;
        let tone = self.tone.of(&d.pitch);
        let columns = tone.len() / tone::ROWS;
        let tone = row(tone, &[1, tone::ROWS, columns])?;
        let coarse = body.run(tvec![
            style.clone(),
            row(self.pitch_in.halve(&d.pitch), &[1, 1, frames])?,
            row(self.loudness_in.halve(&d.loudness), &[1, 1, frames])?,
            d.sounds.clone().into(),
            tone.clone(),
        ])?;
        if !wanted() {
            return Ok(None);
        }
        // One more column in front, the mirror of the second.
        let coarse = coarse[0].to_plain_array_view::<f32>()?;
        let mut padded = Vec::with_capacity(128 * columns);
        for r in 0..128 {
            padded.push(coarse[[0, r, 1]]);
            padded.extend((0..columns - 1).map(|c| coarse[[0, r, c]]));
        }
        let coarse = row(padded, &[1, 128, columns])?;
        let spectrum = tail.run(tvec![style, coarse, tone])?;
        let spectrum = spectrum[0].to_plain_array_view::<f32>()?;
        let spectrum: Vec<f32> = spectrum.iter().copied().collect();
        Ok(Some(self.tone.wave(&spectrum)))
    }

    /// The two parts made for this length, which are kept for the next line. They hold their own copy of
    /// many weights, so those for another length go first.
    fn for_length(&mut self, frames: usize) -> TractResult<(Plan, Plan)> {
        if let Some((n, body, tail)) = &self.ready
            && *n == frames
        {
            return Ok((body.clone(), tail.clone()));
        }
        self.ready = None;
        let columns = frames * 120 + 1;
        let (body, tail) = std::thread::scope(|s| {
            let tail = s.spawn(|| open(&self.tail, columns));
            (open(&self.body, frames), tail.join())
        });
        let body = body?;
        let tail = tail.map_err(|_| format_err!("a thread failed"))??;
        self.ready = Some((frames, body.clone(), tail.clone()));
        Ok((body, tail))
    }
}
