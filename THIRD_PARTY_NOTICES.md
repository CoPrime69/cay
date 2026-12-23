# Third-party notices

This file lists every native binary and model Cay ships in its installer or downloads on your PC,
with its licence and source; the licence reading behind each row is in
[ADR-0014](docs/adr/0014-licences.md). `THIRD_PARTY_LICENCES.txt`, beside `cay.exe` in the installer and
the zip, holds the licence text of every Rust crate linked into Cay's programs.

Third-party binaries run exactly as their makers built them; Cay does not sign them.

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
| llama.cpp `llama-server` and ggml | MIT; vendored nlohmann/json, MIT (`licenses/LICENSE-jsonhpp`) | [ggml-org/llama.cpp](https://github.com/ggml-org/llama.cpp) | Downloaded from its release: the CPU build, and the CUDA build on NVIDIA or Vulkan on another GPU |
| NVIDIA CUDA runtime and cuBLAS (`cudart`, `cublas`, `cublasLt`) | NVIDIA CUDA Toolkit EULA (proprietary) | [llama.cpp's release assets](https://github.com/ggml-org/llama.cpp/releases) | Downloaded on NVIDIA PCs only, with the CUDA build; Cay never hosts them |
| Visual C++ runtime (`msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll`) | Microsoft Visual Studio licence, Distributable Code (proprietary) | Visual Studio's `VC\Redist` folder ([what may be distributed](https://learn.microsoft.com/en-us/visualstudio/releases/2022/redistribution)) | In the installer and the zip, unmodified; `llama-server` needs it |

## Models

| Model | Licence | Source | How Cay delivers it |
| --- | --- | --- | --- |
| IndicXlit | MIT (code and models) | [AI4Bharat/IndicXlit](https://github.com/AI4Bharat/IndicXlit) | Downloaded with the speech model; converted to ONNX by Cay |
| Kitten TTS 2 Mini | Apache-2.0 | [KittenML/kitten-tts-2-mini](https://huggingface.co/KittenML/kitten-tts-2-mini) | Downloaded from its makers, unchanged, when a GPU is found; Cay's voice |
| Qwen3-1.7B | Apache-2.0 | [Qwen/Qwen3-1.7B](https://huggingface.co/Qwen/Qwen3-1.7B) | Downloaded at first run when a GPU is found; Cay's version is changed (Cay's LoRA merged in, quantised to GGUF) |
| Qwen3-0.6B | Apache-2.0 | [Qwen/Qwen3-0.6B](https://huggingface.co/Qwen/Qwen3-0.6B) | Downloaded; the CPU router and the small GPU router; quantised to GGUF |
| Srota (`moorlee/qwen3-asr-0.6b-hinglish`) | Apache-2.0, as granted by its author; a fine-tune of [Qwen/Qwen3-ASR-0.6B](https://huggingface.co/Qwen/Qwen3-ASR-0.6B) (Apache-2.0). Trained on [HiACC](https://zenodo.org/records/15551669), created by Shruti Singh and supervised by Muskaan Singh and Virender Kadyan (CC BY 4.0), and on [OpenSLR-104](https://openslr.org/104/), the MUCS 2021 Hindi-English set from IIT Bombay's Spoken Tutorial project (CC BY-SA 4.0) | [moorlee/qwen3-asr-0.6b-hinglish](https://huggingface.co/moorlee/qwen3-asr-0.6b-hinglish) | Downloaded at first run; the default speech model. On PCs without a usable GPU it runs on the CPU, if you allow that in setup or Settings |
