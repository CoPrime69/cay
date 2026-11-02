"""Export IndicXlit to ONNX for cay-stt's romanising step, and check it against the PyTorch port.

  python training/indicxlit_export.py --release <unpacked release> --out <folder> --words <json with words as keys>

Writes encoder.onnx and decoder.onnx (int8), and vocab.json with both dictionaries. The decoder takes the whole output
so far, as the greedy loop in indicxlit_torch does. Needs torch, onnx and onnxruntime; docs/training.md has the steps.
"""

import argparse
import json
import math
import time
from pathlib import Path

import indicxlit_torch as ix


def export(romaniser, out):
    import torch

    class Encoder(torch.nn.Module):
        def __init__(self, stack):
            super().__init__()
            self.stack = stack

        def forward(self, source):
            keep = (source != ix.PAD)[:, None, None, :]
            memory = self.stack.embed(source)
            for layer in self.stack.layers:
                memory = layer(memory, keep)
            return self.stack.layer_norm(memory)

    class Decoder(torch.nn.Module):
        def __init__(self, stack):
            super().__init__()
            self.stack = stack

        def forward(self, output, memory, source):
            keep = (source != ix.PAD)[:, None, None, :]
            x = self.stack.embed(output)
            n = output.shape[1]
            causal = torch.tril(torch.ones(n, n, dtype=torch.bool))
            for layer in self.stack.layers:
                x = layer(x, causal, memory, keep)
            return self.stack.output_projection(self.stack.layer_norm(x[:, -1]))

    source = torch.tensor([[ix.EOS, 5, 6, 7, ix.EOS], [ix.EOS, 5, 6, ix.EOS, ix.PAD]])
    output = torch.tensor([[ix.EOS, 5, 6], [ix.EOS, 7, 8]])
    encoder, decoder = Encoder(romaniser.encoder.cpu()).eval(), Decoder(romaniser.decoder.cpu()).eval()
    with torch.no_grad():
        memory = encoder(source)
    common = {"opset_version": 17, "dynamo": False}
    torch.onnx.export(encoder, (source,), out / "encoder-float.onnx", input_names=["source"], output_names=["memory"],
                      dynamic_axes={"source": {0: "n", 1: "s"}, "memory": {0: "n", 1: "s"}}, **common)
    torch.onnx.export(decoder, (output, memory, source), out / "decoder-float.onnx",
                      input_names=["output", "memory", "source"], output_names=["scores"],
                      dynamic_axes={"output": {0: "n", 1: "t"}, "memory": {0: "n", 1: "s"}, "source": {0: "n", 1: "s"},
                                    "scores": {0: "n"}}, **common)


def quantize(out):
    from onnxruntime.quantization import QuantType, quantize_dynamic

    for name in ("encoder", "decoder"):
        quantize_dynamic(out / f"{name}-float.onnx", out / f"{name}.onnx", weight_type=QuantType.QInt8)
        (out / f"{name}-float.onnx").unlink()


class Onnx:
    """The greedy loop on onnxruntime, one word at a time, as cay-stt runs it."""

    def __init__(self, out, symbols, target, language):
        import numpy
        import onnxruntime

        self.numpy, self.symbols, self.target, self.language = numpy, symbols, target, language
        options = onnxruntime.SessionOptions()
        options.intra_op_num_threads = 1
        self.encoder = onnxruntime.InferenceSession(out / "encoder.onnx", options)
        self.decoder = onnxruntime.InferenceSession(out / "decoder.onnx", options)

    def romanise(self, word):
        numpy = self.numpy
        source = numpy.array([ix.encode_word(word, self.symbols, self.language)], dtype=numpy.int64)
        memory = self.encoder.run(None, {"source": source})[0]
        output = [ix.EOS]
        for _ in range(ix.MAX_LETTERS):
            feed = {"output": numpy.array([output], dtype=numpy.int64), "memory": memory, "source": source}
            scores = self.decoder.run(None, feed)[0][0]
            scores[[ix.BOS, ix.PAD, ix.UNK]] = -math.inf
            scores[len(ix.SPECIALS) + ix.LETTERS :] = -math.inf
            picked = int(scores.argmax())
            output.append(picked)
            if picked == ix.EOS:
                break
        return "".join(self.target[t] for t in output[1:] if t >= len(ix.SPECIALS))


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", maxsplit=1)[0])
    parser.add_argument("--release", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--words", type=Path, required=True)
    parser.add_argument("--sample", type=int, default=2000)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)

    romaniser = ix.Romaniser(args.release)
    words = sorted(json.loads(args.words.read_text(encoding="utf-8")))
    step = max(1, len(words) // args.sample)
    words = words[::step][: args.sample]
    expected = romaniser.romanise(words)
    export(romaniser, args.out)
    quantize(args.out)
    (args.out / "vocab.json").write_text(
        json.dumps({"source": romaniser.symbols, "target": romaniser.target, "language": romaniser.language},
                   ensure_ascii=False), encoding="utf-8")

    onnx = Onnx(args.out, romaniser.symbols, romaniser.target, romaniser.language)
    took, same = [], 0
    for word in words:
        start = time.perf_counter()
        got = onnx.romanise(word)
        took.append(time.perf_counter() - start)
        same += got == expected[word]
    took.sort()
    report = {
        "words": len(words),
        "same_as_pytorch": same / len(words),
        "ms_per_word_p50": 1000 * took[len(took) // 2],
        "ms_per_word_p95": 1000 * took[int(len(took) * 0.95)],
        "mb": {p.name: round(p.stat().st_size / 2**20, 1) for p in args.out.iterdir()},
    }
    print(json.dumps(report, indent=1))
    return 0 if report["same_as_pytorch"] >= 0.98 else 1


if __name__ == "__main__":
    raise SystemExit(main())
