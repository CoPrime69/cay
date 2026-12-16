# Third-party notices

This file lists every native binary and model Cay ships in its installer or downloads on your PC,
with its licence and source; the licence reading behind each row is in
[ADR-0014](docs/adr/0014-licences.md). Every shipped crate's licence will be added here, generated
by `cargo about`, once crates ship. The installer carries each licence's full text.

Third-party binaries (`llama-server` and ggml, sherpa-onnx, ONNX Runtime) ship exactly as their
upstream projects built them; Cay does not sign them.

## Data inside `cay.exe`

`webpki-root-certs` (CDLA-Permissive-2.0, [its text](https://cdla.dev/permissive-2-0/); source
[rustls/webpki-roots](https://github.com/rustls/webpki-roots)) is linked into `cay.exe` through `ureq`.
Cay never reads it: downloads use the operating system's certificate store.

The Urbanist font (SIL Open Font License 1.1, [its text](website/assets/fonts/OFL.txt); source
[coreyhu/Urbanist](https://github.com/coreyhu/Urbanist)), its Latin part, is the text of Cay's windows.

## Ideas and code from other projects

The instant commands, the terminal rules, Preview only, saved routines, the coding agent tools and the planner loop follow
[Freefall](https://github.com/walidboulanouar/freefall) (MIT, Copyright (c) 2026 Freefall contributors).

<details><summary>Its licence</summary>

MIT License

Copyright (c) 2026 Freefall contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

</details>

## Native binaries

| Component | Licence | Source | How Cay delivers it |
| --- | --- | --- | --- |
| llama.cpp `llama-server` and ggml | MIT; vendored nlohmann/json, MIT (`licenses/LICENSE-jsonhpp`) | [ggml-org/llama.cpp](https://github.com/ggml-org/llama.cpp) | CPU build in the installer; CUDA build on NVIDIA, or Vulkan on another GPU, downloaded from its release |
| NVIDIA CUDA runtime and cuBLAS (`cudart`, `cublas`, `cublasLt`) | NVIDIA CUDA Toolkit EULA (proprietary) | [llama.cpp's release assets](https://github.com/ggml-org/llama.cpp/releases) | Downloaded on NVIDIA PCs only, with the CUDA build; Cay never hosts them |
| sherpa-onnx shared libraries (`no-tts` build) | Apache-2.0 | [k2-fsa/sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) | In the installer |
| ONNX Runtime (`onnxruntime.dll`, from sherpa-onnx's package) | MIT, with Microsoft's `ThirdPartyNotices.txt` | [microsoft/onnxruntime](https://github.com/microsoft/onnxruntime) | In the installer |

## Models

| Model | Licence | Source | How Cay delivers it |
| --- | --- | --- | --- |
| Silero VAD v6 | MIT | [snakers4/silero-vad](https://github.com/snakers4/silero-vad) | In the installer |
| Smart Turn v3.2 (int8) | BSD-2-Clause | [pipecat-ai/smart-turn](https://github.com/pipecat-ai/smart-turn), [pipecat-ai/smart-turn-v3](https://huggingface.co/pipecat-ai/smart-turn-v3) | In the installer |
| IndicXlit | MIT (code and models) | [AI4Bharat/IndicXlit](https://github.com/AI4Bharat/IndicXlit) | In the installer, converted to ONNX by Cay |
| Qwen3-1.7B | Apache-2.0 | [Qwen/Qwen3-1.7B](https://huggingface.co/Qwen/Qwen3-1.7B) | Downloaded at first run when a GPU is found; Cay's version is changed (Cay's LoRA merged in, quantised to GGUF) |
| Qwen3-0.6B | Apache-2.0 | [Qwen/Qwen3-0.6B](https://huggingface.co/Qwen/Qwen3-0.6B) | Downloaded; the CPU router and the small GPU router; quantised to GGUF |
| Qwen3-VL-2B-Instruct and its mmproj | Apache-2.0 | [Qwen/Qwen3-VL-2B-Instruct](https://huggingface.co/Qwen/Qwen3-VL-2B-Instruct) | Downloaded only when you turn vision on; quantised to GGUF |
| Srota (`moorlee/qwen3-asr-0.6b-hinglish`) | Apache-2.0, as granted by its author; a fine-tune of [Qwen/Qwen3-ASR-0.6B](https://huggingface.co/Qwen/Qwen3-ASR-0.6B) (Apache-2.0). Trained on [HiACC](https://zenodo.org/records/15551669), created by Shruti Singh and supervised by Muskaan Singh and Virender Kadyan (CC BY 4.0), and on [OpenSLR-104](https://openslr.org/104/), the MUCS 2021 Hindi-English set from IIT Bombay's Spoken Tutorial project (CC BY-SA 4.0) | [moorlee/qwen3-asr-0.6b-hinglish](https://huggingface.co/moorlee/qwen3-asr-0.6b-hinglish) | Downloaded at first run; the default speech model. On PCs without a usable GPU it runs on the CPU, if you allow that in setup or Settings |
| Moonshine streaming speech models (English) | MIT | [moonshine-ai/moonshine](https://github.com/moonshine-ai/moonshine) | Downloaded; used for English-only speech while a game runs or the GPU is busy, and on PCs without a usable GPU when Srota on the CPU is not allowed |
