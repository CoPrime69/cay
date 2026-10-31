# Third-party notices

This file lists every native binary and model Cay ships in its installer or downloads on your PC,
with its licence and source; the licence reading behind each row is in
[ADR-0014](docs/adr/0014-licences.md). Every shipped crate's licence will be added here, generated
by `cargo about`, once crates ship. The installer carries each licence's full text.

Third-party binaries (`llama-server` and ggml, sherpa-onnx, ONNX Runtime, the Visual C++ runtime)
ship exactly as their upstream projects built them; Cay does not sign them.

**NVIDIA's CUDA runtime and cuBLAS DLLs are not in Cay's installer.** They are NVIDIA proprietary
software under the [NVIDIA CUDA Toolkit EULA](https://docs.nvidia.com/cuda/eula/index.html), not an
open-source licence. On PCs with an NVIDIA GPU only, Cay downloads them at first run from llama.cpp's
own [GitHub releases](https://github.com/ggml-org/llama.cpp/releases), pinned by URL and SHA-256.
Cay does not host them.

## Native binaries

| Component | Licence | Source | How Cay delivers it |
| --- | --- | --- | --- |
| llama.cpp `llama-server` and ggml | MIT; vendored nlohmann/json, MIT (`licenses/LICENSE-jsonhpp`) | [ggml-org/llama.cpp](https://github.com/ggml-org/llama.cpp) | CPU build in the installer; Vulkan and CUDA builds downloaded at first run when a GPU is found |
| sherpa-onnx shared libraries (`no-tts` build) | Apache-2.0 | [k2-fsa/sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) | In the installer |
| ONNX Runtime (`onnxruntime.dll`, from sherpa-onnx's package) | MIT, with Microsoft's `ThirdPartyNotices.txt` | [microsoft/onnxruntime](https://github.com/microsoft/onnxruntime) | In the installer |
| Visual C++ runtime DLLs | Microsoft Visual Studio 2022 licence, Distributable Code; redistributed unmodified | [Visual Studio 2022 redistribution list](https://learn.microsoft.com/en-us/visualstudio/releases/2022/redistribution) | In the installer, beside the binaries that need them |
| NVIDIA CUDA runtime and cuBLAS (`cudart`, `cublas`, `cublasLt`) | NVIDIA CUDA Toolkit EULA (proprietary) | NVIDIA, via [llama.cpp releases](https://github.com/ggml-org/llama.cpp/releases) | Not in the installer; downloaded at first run on NVIDIA PCs only |

## Models

| Model | Licence | Source | How Cay delivers it |
| --- | --- | --- | --- |
| Silero VAD v6 | MIT | [snakers4/silero-vad](https://github.com/snakers4/silero-vad) | In the installer |
| Smart Turn v3.2 (int8) | BSD-2-Clause | [pipecat-ai/smart-turn](https://github.com/pipecat-ai/smart-turn), [pipecat-ai/smart-turn-v3](https://huggingface.co/pipecat-ai/smart-turn-v3) | In the installer |
| IndicXlit | MIT (code and models) | [AI4Bharat/IndicXlit](https://github.com/AI4Bharat/IndicXlit) | In the installer, converted to ONNX by Cay |
| Qwen3-1.7B | Apache-2.0 | [Qwen/Qwen3-1.7B](https://huggingface.co/Qwen/Qwen3-1.7B) | Downloaded at first run when a GPU is found; Cay's version is changed (Cay's LoRA merged in, quantised to GGUF) |
| Qwen3-0.6B | Apache-2.0 | [Qwen/Qwen3-0.6B](https://huggingface.co/Qwen/Qwen3-0.6B) | Downloaded (the CPU pack); quantised to GGUF |
| Qwen3-VL-2B-Instruct and its mmproj | Apache-2.0 | [Qwen/Qwen3-VL-2B-Instruct](https://huggingface.co/Qwen/Qwen3-VL-2B-Instruct) | Downloaded only when you turn vision on; quantised to GGUF |
| Srota (`moorlee/qwen3-asr-0.6b-hinglish`) | Apache-2.0, as granted by its author; a fine-tune of [Qwen/Qwen3-ASR-0.6B](https://huggingface.co/Qwen/Qwen3-ASR-0.6B) (Apache-2.0). Trained on [HiACC](https://zenodo.org/records/15551669) by Shruti Singh, Muskaan Singh and Virender Kadyan (CC BY 4.0), and on [OpenSLR-104](https://openslr.org/104/), the MUCS 2021 Hindi-English set from IIT Bombay's Spoken Tutorial project (CC BY-SA 4.0) | [moorlee/qwen3-asr-0.6b-hinglish](https://huggingface.co/moorlee/qwen3-asr-0.6b-hinglish) | Downloaded at first run when a GPU is found |
