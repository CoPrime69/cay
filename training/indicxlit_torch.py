"""IndicXlit's Hindi-to-Latin model (MIT, AI4Bharat) without fairseq, whose packages do not install on current Python.

This is the network the checkpoint was trained as: fairseq's transformer with pre-norm layers, a layer norm on the
embeddings and sinusoidal positions. Words are decoded greedily, as the runtime step decodes them, each distinct word
only once. torch is imported only when a model is loaded.
"""

import argparse
import math
import unicodedata
import zipfile
from pathlib import Path

SPECIALS = ["<s>", "<pad>", "</s>", "<unk>"]
BOS, PAD, EOS, UNK = range(4)
LETTERS = 26  # the first symbols of the Latin dictionary; the rest are made-up words and language tokens
MAX_LETTERS = 64


def read_dictionary(lines):
    """Fairseq's order: the four specials, then the file's symbols."""
    return SPECIALS + [line.rsplit(" ", 1)[0] for line in lines if line.strip()]


def clean_word(word):
    """Decomposes the precomposed nukta letters, which the model's vocabulary holds apart, and drops the joiners."""
    return unicodedata.normalize("NFD", word).replace("\u200c", "").replace("\u200d", "")


def encode_word(word, symbols, language):
    """The language token, the letters, then end of sentence."""
    letters = [symbols.get(c, UNK) for c in clean_word(word)[:MAX_LETTERS]]
    return [symbols[f"__{language}__"], *letters, EOS]


def build_stack(torch):
    nn, functional = torch.nn, torch.nn.functional

    class Attention(nn.Module):
        def __init__(self, dim, heads):
            super().__init__()
            self.heads = heads
            self.k_proj, self.v_proj, self.q_proj = nn.Linear(dim, dim), nn.Linear(dim, dim), nn.Linear(dim, dim)
            self.out_proj = nn.Linear(dim, dim)

        def forward(self, query, key, mask):
            split = lambda x: x.view(x.shape[0], x.shape[1], self.heads, -1).transpose(1, 2)
            out = functional.scaled_dot_product_attention(
                split(self.q_proj(query)), split(self.k_proj(key)), split(self.v_proj(key)), attn_mask=mask
            )
            return self.out_proj(out.transpose(1, 2).reshape(query.shape))

    class Layer(nn.Module):
        def __init__(self, dim, ffn, heads, cross):
            super().__init__()
            self.self_attn = Attention(dim, heads)
            self.self_attn_layer_norm = nn.LayerNorm(dim)
            if cross:
                self.encoder_attn = Attention(dim, heads)
                self.encoder_attn_layer_norm = nn.LayerNorm(dim)
            self.fc1, self.fc2 = nn.Linear(dim, ffn), nn.Linear(ffn, dim)
            self.final_layer_norm = nn.LayerNorm(dim)

        def forward(self, x, self_mask, memory=None, memory_mask=None):
            y = self.self_attn_layer_norm(x)
            x = x + self.self_attn(y, y, self_mask)
            if memory is not None:
                x = x + self.encoder_attn(self.encoder_attn_layer_norm(x), memory, memory_mask)
            return x + self.fc2(functional.gelu(self.fc1(self.final_layer_norm(x))))

    class Stack(nn.Module):
        def __init__(self, vocab, dim, ffn, heads, layers, cross):
            super().__init__()
            self.dim = dim
            self.embed_tokens = nn.Embedding(vocab, dim, padding_idx=PAD)
            self.layernorm_embedding = nn.LayerNorm(dim)
            self.layers = nn.ModuleList(Layer(dim, ffn, heads, cross) for _ in range(layers))
            self.layer_norm = nn.LayerNorm(dim)
            if cross:
                self.output_projection = nn.Linear(dim, vocab, bias=False)

        def embed(self, tokens):
            half = self.dim // 2
            rate = torch.exp(torch.arange(half, device=tokens.device) * -(math.log(10000) / (half - 1)))
            # Fairseq's positions start at the padding index + 1.
            place = (torch.arange(tokens.shape[1], device=tokens.device) + PAD + 1)[:, None] * rate[None]
            position = torch.cat([place.sin(), place.cos()], dim=1)[None] * (tokens != PAD)[:, :, None]
            return self.layernorm_embedding(self.embed_tokens(tokens) * math.sqrt(self.dim) + position)

    return Stack


class Romaniser:
    """Romanises Devanagari words, or with `to_devanagari` and the en-indic release the other way. `folder` is the unpacked release."""

    def __init__(self, folder, device="cpu", language="hi", batch=1024, to_devanagari=False):
        import torch

        self.torch, self.device, self.language, self.batch = torch, device, language, batch
        with torch.serialization.safe_globals([argparse.Namespace]):
            state = torch.load(Path(folder) / "transformer" / "indicxlit.pt", map_location="cpu", weights_only=True)
        tokens = [f"__{name}__" for name in language_list(state["cfg"]["task"])]
        read = lambda name: (Path(folder) / "corpus-bin" / name).read_text(encoding="utf-8").splitlines()
        sides = ("dict.en.txt", f"dict.{language}.txt") if to_devanagari else (f"dict.{language}.txt", "dict.en.txt")
        source = read_dictionary(read(sides[0])) + tokens
        self.target = read_dictionary(read(sides[1])) + tokens
        # The release's Latin dictionary ends in made-up words after its letters; the Devanagari one only in the tokens.
        self.allowed = len(self.target) - len(tokens) if to_devanagari else len(SPECIALS) + LETTERS
        self.symbols = {symbol: index for index, symbol in enumerate(source)}
        weights = state["model"]
        vocab = weights["encoder.embed_tokens.weight"].shape[0], weights["decoder.embed_tokens.weight"].shape[0]
        if vocab != (len(source), len(self.target)):
            raise ValueError(f"the dictionaries do not fit the checkpoint: {vocab}, {len(source), len(self.target)}")
        stack = build_stack(torch)
        self.encoder = stack(vocab[0], 256, 1024, 4, 6, False)
        self.decoder = stack(vocab[1], 256, 1024, 4, 6, True)
        for part, prefix in ((self.encoder, "encoder."), (self.decoder, "decoder.")):
            kept = {k[len(prefix) :]: v for k, v in weights.items() if k.startswith(prefix)}
            part.load_state_dict({k: v for k, v in kept.items() if "version" not in k and "embed_positions" not in k})
            part.to(device).eval()

    def _decode(self, words):
        torch = self.torch
        encoded = [encode_word(word, self.symbols, self.language) for word in words]
        width = max(map(len, encoded))
        source = torch.tensor([row + [PAD] * (width - len(row)) for row in encoded], device=self.device)
        keep = (source != PAD)[:, None, None, :]
        memory = self.encoder.embed(source)
        for layer in self.encoder.layers:
            memory = layer(memory, keep)
        memory = self.encoder.layer_norm(memory)
        out = torch.full((len(words), 1), EOS, device=self.device)
        done = torch.zeros(len(words), dtype=torch.bool, device=self.device)
        for _ in range(MAX_LETTERS):
            x = self.decoder.embed(out)
            causal = torch.tril(torch.ones(out.shape[1], out.shape[1], dtype=torch.bool, device=self.device))
            for layer in self.decoder.layers:
                x = layer(x, causal, memory, keep)
            scores = self.decoder.output_projection(self.decoder.layer_norm(x[:, -1]))
            scores[:, [BOS, PAD, UNK]] = -math.inf
            scores[:, self.allowed :] = -math.inf
            picked = scores.argmax(-1).masked_fill(done, PAD)
            out = torch.cat([out, picked[:, None]], dim=1)
            done |= picked == EOS
            if done.all():
                break
        return ["".join(self.target[t] for t in row[1:].tolist() if t >= len(SPECIALS)) for row in out]

    def romanise(self, words):
        """{word: romanised} for the given Devanagari words."""
        distinct = sorted(set(words), key=len)
        found = {}
        with self.torch.inference_mode():
            for start in range(0, len(distinct), self.batch):
                part = distinct[start : start + self.batch]
                found.update(zip(part, self._decode(part)))
        return found


def language_list(task):
    """Fairseq's order: the sorted languages of the checkpoint's language pairs."""
    pairs = task["lang_pairs"] if isinstance(task, dict) else task.lang_pairs
    pairs = pairs.split(",") if isinstance(pairs, str) else pairs
    return sorted({side for pair in pairs for side in pair.split("-")})


def unpack(archive, folder):
    """Only the checkpoint and the two dictionaries the Hindi model needs."""
    with zipfile.ZipFile(archive) as z:
        for name in z.namelist():
            if name.startswith("transformer/") or name in ("corpus-bin/dict.hi.txt", "corpus-bin/dict.en.txt"):
                z.extract(name, folder)
