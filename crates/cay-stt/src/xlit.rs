//! IndicXlit: writes the Devanagari in Srota's text in Latin letters. A hand-set table goes first,
//! then the model's greedy loop, one word at a time. English and numbers pass through untouched.
//!
//! This file alone reads a file, the three model files `cay.exe` has hashed; nothing here writes one.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use tract_onnx::pb::{GraphProto, TensorProto};
use tract_onnx::prelude::*;

pub const ENCODER: &str = "indicxlit-encoder.onnx";
pub const DECODER: &str = "indicxlit-decoder.onnx";
pub const VOCAB: &str = "indicxlit-vocab.json";

/// Fairseq's specials, in its order.
const BOS: usize = 0;
const PAD: usize = 1;
const EOS: usize = 2;
const UNK: usize = 3;
const SPECIALS: usize = 4;
/// The first symbols of the Latin dictionary; the rest are made-up words and language tokens.
const LETTERS: usize = 26;
const MAX_LETTERS: usize = 64;
/// Words kept once written, as a command is sent again and again while it is spoken (est.).
const MAX_WRITTEN: usize = 256;

/// Hand-set Latin spellings for common words, which win over the model's look-alikes.
const OVERRIDES: &str = include_str!("../../../training/romanise_overrides.tsv");

type Plan = Arc<TypedRunnableModel>;

#[derive(serde::Deserialize)]
struct Vocab {
    source: HashMap<String, i64>,
    target: Vec<String>,
    language: String,
}

pub struct Romaniser {
    encoder: Plan,
    decoder: Plan,
    source: HashMap<String, i64>,
    target: Vec<String>,
    language: i64,
    overrides: HashMap<String, &'static str>,
    /// Only in memory, like the words themselves.
    written: RefCell<HashMap<String, String>>,
}

/// A loading or inference failure. Holds no text, since a model's error can quote its input.
#[derive(Debug, thiserror::Error)]
pub enum XlitError {
    #[error("cannot read a model file")]
    Read,
    #[error("a model file is not what this build expects")]
    Model,
    #[error("the model failed on a word")]
    Run,
}

impl Romaniser {
    /// Loads the model files from `dir`.
    pub fn load(dir: &Path) -> Result<Romaniser, XlitError> {
        let vocab: Vocab =
            serde_json::from_slice(&std::fs::read(dir.join(VOCAB)).map_err(|_| XlitError::Read)?)
                .map_err(|_| XlitError::Model)?;
        let language = *vocab
            .source
            .get(&format!("__{}__", vocab.language))
            .ok_or(XlitError::Model)?;
        Ok(Romaniser {
            encoder: plan(&dir.join(ENCODER))?,
            decoder: plan(&dir.join(DECODER))?,
            source: vocab.source,
            target: vocab.target,
            language,
            overrides: overrides(),
            written: RefCell::default(),
        })
    }

    /// `text` with each Devanagari span in Latin letters, Devanagari digits as digits and a danda as
    /// a full stop. Everything else is left as it is.
    pub fn text(&self, text: &str) -> Result<String, XlitError> {
        let mut out = String::with_capacity(text.len());
        let mut span = String::new();
        for c in text.chars() {
            if in_span(c) {
                span.push(c);
                continue;
            }
            self.flush(&mut span, &mut out)?;
            match c {
                '\u{0966}'..='\u{096f}' => {
                    out.push(char::from(b'0' + (c as u32 - 0x0966) as u8));
                }
                '\u{0964}' | '\u{0965}' | '\u{0970}' => out.push('.'),
                _ => out.push(c),
            }
        }
        self.flush(&mut span, &mut out)?;
        Ok(out)
    }

    fn flush(&self, span: &mut String, out: &mut String) -> Result<(), XlitError> {
        if !span.is_empty() {
            out.push_str(&self.word(span)?);
            span.clear();
        }
        Ok(())
    }

    /// One Devanagari word: the table, then the model.
    pub fn word(&self, word: &str) -> Result<String, XlitError> {
        if let Some(latin) = self.overrides.get(&clean_word(word).collect::<String>()) {
            return Ok((*latin).to_owned());
        }
        let mut written = self.written.borrow_mut();
        if let Some(latin) = written.get(word) {
            return Ok(latin.clone());
        }
        let latin = self.greedy(word)?;
        if written.len() == MAX_WRITTEN {
            written.clear();
        }
        written.insert(word.to_owned(), latin.clone());
        Ok(latin)
    }

    fn greedy(&self, word: &str) -> Result<String, XlitError> {
        let mut source = vec![self.language];
        source.extend(clean_word(word).take(MAX_LETTERS).map(|c| self.symbol(c)));
        source.push(EOS as i64);
        let source = row(&source)?;
        let memory = self
            .encoder
            .run(tvec![source.clone().into()])
            .map_err(|_| XlitError::Run)?
            .remove(0);
        let mut output = vec![EOS as i64];
        let mut latin = String::new();
        for _ in 0..MAX_LETTERS {
            let scores = self
                .decoder
                .run(tvec![
                    row(&output)?.into(),
                    memory.clone(),
                    source.clone().into()
                ])
                .map_err(|_| XlitError::Run)?;
            let scores = scores[0]
                .to_plain_array_view::<f32>()
                .map_err(|_| XlitError::Run)?;
            let picked = pick(scores.as_slice().ok_or(XlitError::Run)?);
            if picked == EOS {
                break;
            }
            output.push(picked as i64);
            if let Some(letter) = self.target.get(picked).filter(|_| picked >= SPECIALS) {
                latin.push_str(letter);
            }
        }
        Ok(latin)
    }

    fn symbol(&self, c: char) -> i64 {
        let mut buf = [0u8; 4];
        self.source
            .get(&*c.encode_utf8(&mut buf))
            .copied()
            .unwrap_or(UNK as i64)
    }
}

/// The best token that may be written: never a special but end of sentence, and never one of the
/// made-up words past the alphabet.
fn pick(scores: &[f32]) -> usize {
    let mut best = (EOS, f32::NEG_INFINITY);
    for (i, &s) in scores.iter().enumerate().take(SPECIALS + LETTERS) {
        if !matches!(i, BOS | PAD | UNK) && s > best.1 {
            best = (i, s);
        }
    }
    best.0
}

fn plan(path: &Path) -> Result<Plan, XlitError> {
    let bytes = std::fs::read(path).map_err(|_| XlitError::Read)?;
    let onnx = tract_onnx::onnx();
    let mut proto = onnx
        .proto_model_for_read(&mut bytes.as_slice())
        .map_err(|_| XlitError::Model)?;
    dequantize(proto.graph.as_mut().ok_or(XlitError::Model)?).ok_or(XlitError::Model)?;
    onnx.model_for_proto_model(&proto)
        .and_then(|m| m.into_optimized())
        .and_then(|m| m.into_runnable())
        .map_err(|_| XlitError::Model)
}

/// Puts the model's matrix products back on floats. Each is `DynamicQuantizeLinear` on its input, then
/// `MatMulInteger` with int8 weights, then `Cast` and `Mul` by the two scales, and tract runs that shape
/// about twenty times slower than a float product. The weights stay the int8 values the file holds.
/// `None` when the file is not that shape.
fn dequantize(graph: &mut GraphProto) -> Option<()> {
    let mut gone: HashSet<String> = HashSet::new();
    let mut weights = Vec::new();
    let mut products = Vec::new();
    for at in 0..graph.node.len() {
        let product = &graph.node[at];
        if product.op_type != "MatMulInteger" {
            continue;
        }
        let user_of = |output: &str| {
            graph
                .node
                .iter()
                .find(|n| n.input.iter().any(|i| i == output))
        };
        let quantized = graph
            .node
            .iter()
            .find(|n| n.output.first() == product.input.first())?;
        let input = quantized.input.first()?.clone();
        let cast = user_of(product.output.first()?)?;
        let scaled = user_of(cast.output.first()?)?;
        let output = scaled.output.first()?.clone();
        let scales = scaled.input.get(1)?.clone();
        let stem = product.input.get(1)?.strip_suffix("_quantized")?.to_owned();
        let name = format!("{stem}_float");
        if !weights.iter().any(|w: &TensorProto| w.name == name) {
            weights.push(float_weights(graph, &stem, &name)?);
        }
        gone.extend([cast.output[0].clone(), output.clone(), scales]);
        products.push((at, input, name, output));
    }
    for (at, input, name, output) in products {
        let node = &mut graph.node[at];
        node.op_type = "MatMul".into();
        node.input = vec![input, name];
        node.output = vec![output.clone()];
        node.name = output;
    }
    graph.node.retain(|n| {
        n.op_type != "DynamicQuantizeLinear"
            && (n.op_type == "MatMul" || !n.output.iter().any(|o| gone.contains(o)))
    });
    graph.initializer.extend(weights);
    Some(())
}

/// The weights `<stem>_quantized` as floats, from its `_scale` and `_zero_point`.
fn float_weights(graph: &GraphProto, stem: &str, name: &str) -> Option<TensorProto> {
    let find = |suffix: &str| {
        let wanted = format!("{stem}{suffix}");
        graph.initializer.iter().find(|i| i.name == wanted)
    };
    let (weights, scale, zero) = (find("_quantized")?, find("_scale")?, find("_zero_point")?);
    let scale = match scale.float_data.first() {
        Some(s) => *s,
        None => f32::from_le_bytes(scale.raw_data.get(..4)?.try_into().ok()?),
    };
    let zero = *zero.int32_data.first()? as f32;
    Some(TensorProto {
        name: name.to_owned(),
        dims: weights.dims.clone(),
        data_type: 1,
        float_data: weights
            .raw_data
            .iter()
            .map(|&w| (w as i8 as f32 - zero) * scale)
            .collect(),
        ..TensorProto::default()
    })
}

fn row(ids: &[i64]) -> Result<Tensor, XlitError> {
    Tensor::from_shape(&[1, ids.len()], ids).map_err(|_| XlitError::Run)
}

/// Keyed as [`clean_word`] writes a word, since a nukta letter can be one character or two.
fn overrides() -> HashMap<String, &'static str> {
    OVERRIDES
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('\t'))
        .map(|(word, latin)| (clean_word(word).collect(), latin))
        .collect()
}

fn in_span(c: char) -> bool {
    matches!(c, '\u{0900}'..='\u{0963}' | '\u{0971}'..='\u{097f}' | '\u{a8e0}'..='\u{a8ff}' | '\u{200c}' | '\u{200d}')
}

/// Splits the precomposed nukta letters, which the model's vocabulary holds apart, and drops the
/// joiners. These are the only Devanagari characters NFD changes.
fn clean_word(word: &str) -> impl Iterator<Item = char> + '_ {
    word.chars()
        .filter(|c| !matches!(c, '\u{200c}' | '\u{200d}'))
        .flat_map(|c| {
            let base = match c {
                '\u{0929}' => Some('\u{0928}'),
                '\u{0931}' => Some('\u{0930}'),
                '\u{0934}' => Some('\u{0933}'),
                '\u{0958}' => Some('\u{0915}'),
                '\u{0959}' => Some('\u{0916}'),
                '\u{095a}' => Some('\u{0917}'),
                '\u{095b}' => Some('\u{091c}'),
                '\u{095c}' => Some('\u{0921}'),
                '\u{095d}' => Some('\u{0922}'),
                '\u{095e}' => Some('\u{092b}'),
                '\u{095f}' => Some('\u{092f}'),
                _ => None,
            };
            match base {
                Some(b) => [Some(b), Some('\u{093c}')],
                None => [Some(c), None],
            }
            .into_iter()
            .flatten()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_read_and_a_comment_is_not_a_word() {
        let t = overrides();
        assert_eq!(t.get("है"), Some(&"hai"));
        assert!(t.keys().all(|k| !k.starts_with('#')));
        assert!(t.len() > 200);
    }

    #[test]
    fn a_table_word_is_found_however_its_nukta_is_written() {
        let t = overrides();
        for word in ["थो\u{095c}ा", "थो\u{0921}\u{093c}ा"] {
            let key: String = clean_word(word).collect();
            assert_eq!(t.get(&key), Some(&"thoda"));
        }
        assert_eq!(t.get("बैंड"), Some(&"band"));
    }

    #[test]
    fn a_nukta_letter_comes_apart_and_a_joiner_goes() {
        let got: String = clean_word("\u{095c}\u{200d}\u{0915}").collect();
        assert_eq!(got, "\u{0921}\u{093c}\u{0915}");
    }

    #[test]
    fn the_pick_never_writes_a_special_or_a_made_up_word() {
        let mut scores = vec![0.0; 54];
        scores[BOS] = 9.0;
        scores[UNK] = 9.0;
        scores[SPECIALS + LETTERS] = 9.0;
        scores[SPECIALS + 1] = 1.0;
        assert_eq!(pick(&scores), SPECIALS + 1);
    }

    /// Runs the real models. `CAY_XLIT_DIR` holds them under their shipped names and
    /// `CAY_XLIT_WORDS` is a training run's `romanised_words.json`.
    #[test]
    #[ignore = "needs the model files"]
    fn the_rust_loop_agrees_with_the_training_table() {
        let dir = std::env::var("CAY_XLIT_DIR").expect("CAY_XLIT_DIR");
        let words = std::env::var("CAY_XLIT_WORDS").expect("CAY_XLIT_WORDS");
        let table: std::collections::BTreeMap<String, String> =
            serde_json::from_slice(&std::fs::read(words).expect("read words")).expect("parse");
        let x = Romaniser::load(Path::new(&dir)).expect("load");
        let step = (table.len() / 2000).max(1);
        let (mut total, mut same) = (0, 0);
        let start = std::time::Instant::now();
        for (word, want) in table.iter().step_by(step) {
            total += 1;
            same += usize::from(x.word(word).expect("word") == *want);
        }
        let rate = same as f64 / total as f64;
        let ms = start.elapsed().as_millis() as f64 / total as f64;
        println!("parity {same}/{total} = {rate:.4}, {ms:.1} ms per word");
        assert!(rate >= 0.98, "parity {rate}");
    }

    /// Latin passes through and a whole line reads back with the table's spelling. Same models.
    #[test]
    #[ignore = "needs the model files"]
    fn only_devanagari_spans_change() {
        let dir = std::env::var("CAY_XLIT_DIR").expect("CAY_XLIT_DIR");
        let x = Romaniser::load(Path::new(&dir)).expect("load");
        assert_eq!(x.text("Chrome खोलो 5 है।").unwrap(), {
            let word = x.word("खोलो").unwrap();
            format!("Chrome {word} 5 hai.")
        });
        assert_eq!(x.text("open notepad").unwrap(), "open notepad");
    }
}
