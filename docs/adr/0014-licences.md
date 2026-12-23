# ADR-0014: Licences of every model, dataset and native binary Cay ships, downloads or trains on

- Status: proposed; problems 1 and 5 are decided (2026-11-01), the others await sign-off
- Date: 2026-11-01
- Deciders: CoPrime69 (sign-off)
- Spike: licence reading only (no measurements); every source and the date it was read are in the
  table below

This is an engineering reading of published licence texts, not legal advice.

## Context

Cay is released free to the public under Apache-2.0, and it is meant to be signed through SignPath
Foundation, whose terms ([signpath.org/terms](https://signpath.org/terms), read 2026-11-01) require
an OSI licence for all components, allow no proprietary component in the project except system
libraries, and allow unsigned upstream open-source binaries inside a signed installer. Cay's installer
carries a few small models and runtimes; everything large (the router, the speech model, GPU backends,
the CPU pack, vision) is fetched by Cay's own downloader at first run or later. Cay also plans to
publish its own fine-tuned weights (the router's LoRA, a Hinglish speech fine-tune). Before any of
that ships or trains, each component's licence has to be read at its primary source: can Cay
redistribute it (or have users download it), under which conditions, and does training on a dataset
change what licence the trained weights can be published under.

## Findings

All rows were read on **2026-11-01** at the links given (the model card's licence field and, where
one exists, the licence file in the same repository; the dataset's own page; the vendor's licence
text). No weights were downloaded. "Unverified" marks a point that could not be confirmed at a primary
source.

| # | Item (how Cay uses it) | Licence | Sources read | Redistribution by Cay | Conditions | Effect of training on it | Verdict |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | Qwen3-1.7B (router, downloaded; Cay merges its own LoRA and quantises) | Apache-2.0 | [card](https://huggingface.co/Qwen/Qwen3-1.7B) licence field; [LICENSE](https://huggingface.co/Qwen/Qwen3-1.7B/blob/main/LICENSE) (Apache License 2.0 text); no NOTICE file in the repo | Yes | Give recipients the licence; modified files (the merged, quantised GGUF) carry a notice that Cay changed them | Cay's LoRA is trained on synthetic data only; the merged weights may be published under Apache-2.0 | OK |
| 2 | Qwen3-0.6B (CPU router and small GPU router, downloaded) | Apache-2.0 | [card](https://huggingface.co/Qwen/Qwen3-0.6B); [LICENSE](https://huggingface.co/Qwen/Qwen3-0.6B/blob/main/LICENSE); no NOTICE | Yes | As row 1 | As row 1 | OK |
| 3 | Qwen3.5-0.8B and Qwen3.5-2B (router alternates, only if measurements pick them) | Apache-2.0 | cards ([0.8B](https://huggingface.co/Qwen/Qwen3.5-0.8B), [2B](https://huggingface.co/Qwen/Qwen3.5-2B)); LICENSE files (Apache 2.0 text); no NOTICE | Yes | As row 1 | As row 1 | OK |
| 4 | Qwen3-VL-2B-Instruct + mmproj (optional vision, downloaded) | Apache-2.0 | [card](https://huggingface.co/Qwen/Qwen3-VL-2B-Instruct) licence field (the HF repo has no LICENSE file); [QwenLM/Qwen3-VL LICENSE](https://github.com/QwenLM/Qwen3-VL/blob/main/LICENSE) (Apache 2.0) | Yes | Cay supplies the Apache-2.0 text itself, since the model repo has none | Not trained by Cay | OK |
| 5 | Qwen3-ASR-0.6B (base of Srota; possible base of Cay's speech fine-tune) | Apache-2.0 | [card](https://huggingface.co/Qwen/Qwen3-ASR-0.6B) licence field (no LICENSE file in the HF repo); [QwenLM/Qwen3-ASR LICENSE](https://github.com/QwenLM/Qwen3-ASR/blob/main/LICENSE) (Apache 2.0) | Yes | As row 1 | A fine-tune of it may be published under Apache-2.0 or any terms that keep Apache's conditions for the base | OK |
| 6 | Srota, `moorlee/qwen3-asr-0.6b-hinglish` (the Hinglish speech model and the default; on the GPU, or on the CPU on PCs without a usable GPU if the user allows it; downloaded; mirrored to Cay's own repo) | Apache-2.0 (author's grant) | [card](https://huggingface.co/moorlee/qwen3-asr-0.6b-hinglish) licence field and License section (no LICENSE file in the repo); card names its training data as HiACC + OpenSLR-104 and calls both CC BY 4.0 | Yes, under the author's Apache-2.0 grant | Apache-2.0 notices; attribution of HiACC and OpenSLR-104; the card's own claim about OpenSLR-104 contradicts OpenSLR's page (row 9) | 93% of its training utterances are OpenSLR-104 (card's own split table), so OpenSLR-104's ShareAlike may reach these weights and any fine-tune started from them (problem 1) | Conditions (problem 1) |
| 7 | LFM2.5-1.2B (CPU router alternate) | LFM Open License v1.0 (not OSI) | [card](https://huggingface.co/LiquidAI/LFM2.5-1.2B-Instruct) (`license: other`, `lfm1.0`); [LICENSE](https://huggingface.co/LiquidAI/LFM2.5-1.2B-Instruct/blob/main/LICENSE) | Yes (section 4, Apache-style) | Section 5: commercial use is licensed only to entities under 10 million USD annual revenue; above that, commercial use is not licensed at all | Not trained by Cay | Problem 4 |
| 8 | HiACC (speech fine-tune training and evaluation) | CC BY 4.0 | [Zenodo record 15551669](https://zenodo.org/records/15551669) (licence `cc-by-4.0`, open access, published 2025-05-30) | Cay does not redistribute the data | Attribution (a link to the dataset and its authors in the model card) | No ShareAlike: weights trained on it may be published under any licence, with attribution | OK |
| 9 | OpenSLR-104 / MUCS 2021 Hindi-English (speech fine-tune training; in Srota's training data) | CC BY-SA 4.0 | [openslr.org/104](https://openslr.org/104/) (`License: CC BY-SA 4.0`) | Cay does not redistribute the data | Attribution; ShareAlike on adapted material that is shared | Unsettled: Creative Commons' own guidance ([Using CC-licensed works for AI training](https://creativecommons.org/using-cc-licensed-works-for-ai-training-2/)) says the licence applies only where copyright permission is needed and does not decide whether a trained model is adapted material; if it is, shared weights must carry CC BY-SA 4.0 | Conditions (problem 1) |
| 10 | agarwalayushi/hinglish (a conversational slice for the speech fine-tune) | Compilation labelled CC BY 4.0; each source keeps its own licence (card says so) | [dataset card](https://huggingface.co/datasets/agarwalayushi/hinglish) and its source table; each source's own card | Cay does not redistribute the data | Per source; the card also asks users not to build non-consensual voice clones (Cay trains recognition only) | Verified sources: AI4Bharat Spoken-Tutorial, Kathbath and Mann Ki Baat are CC BY 4.0 on their own cards; Common Voice is CC0 per the compilation, but Mozilla's card now only points to Mozilla Data Collective (terms there unverified); IndicTTS's own licence PDF (IIT Madras) did not load (unverified). No licence on their cards: `ujs/hinglish-compressed` (the code-switched, conversational source), `krishan23/indian_english`, `ar17to/orpheus_tts_english_indian_multispeaker`, `prashantarya/orpheus-tts-Shaurya-dataset`; not public: the three Shekharmeena sources. The Spoken Tutorial content itself is CC BY-SA 4.0 per [spoken-tutorial.org](https://spoken-tutorial.org/about-us), although AI4Bharat's card says CC BY 4.0 | Problem 2 |
| 11 | Indic Parler-TTS (synthetic training commands only; never shipped) | Apache-2.0 | [card](https://huggingface.co/ai4bharat/indic-parler-tts) licence field and License section (gated: access needs only sharing a Hugging Face profile); card lists its data as IndicTTS, LIMMITS and Rasa (CC BY 4.0 per the card) and GLOBE (the card says only "CC V1") | Not redistributed | None for its outputs; Apache-2.0 places no condition on generated audio | Training on its generated audio places no licence condition on the trained weights; Cay's model card credits it | OK |
| 12 | IndicXlit (runtime romanisation, in the installer as ONNX converted by Cay; also romanises training targets) | MIT (code and models) | [LICENSE](https://github.com/AI4Bharat/IndicXlit/blob/master/LICENSE) (MIT); README's License section (code and models MIT); trained on [Aksharantar](https://huggingface.co/datasets/ai4bharat/Aksharantar) (CC BY for manually collected data, CC0 for mined and existing data) | Yes, including Cay's ONNX conversion | Keep the MIT copyright and permission notice | Not trained by Cay | OK |
| 13 | Smart Turn v3 line, v3.2 int8 (end of turn, in the installer) | BSD-2-Clause | [card](https://huggingface.co/pipecat-ai/smart-turn-v3) (`bsd-2-clause`); [pipecat-ai/smart-turn LICENSE](https://github.com/pipecat-ai/smart-turn/blob/main/LICENSE) (BSD-2-Clause); its training data (`smart-turn-data-v3.1-train` and `smart-turn-data-v3.1-test`) is CC BY 4.0 | Yes | Reproduce the copyright notice, conditions and disclaimer in the installer's documentation | Not trained by Cay | OK |
| 14 | Silero VAD v6 (voice detection, in the installer) | MIT | [LICENSE](https://github.com/snakers4/silero-vad/blob/master/LICENSE) (MIT); the ONNX files live in the same repo (`src/silero_vad/data/`) | Yes | Keep the MIT notice | Not trained by Cay | OK |
| 15 | TEN VAD (voice detection candidate) | Apache-2.0 plus extra conditions (not OSI) | [LICENSE](https://github.com/TEN-framework/ten-vad/blob/main/LICENSE) (GitHub reports `NOASSERTION`) | Only under its extra conditions | No deployment that competes with Agora or lets others compete or build applications; deployment only for your own application and its direct end users; derivatives stay under these terms | Not trained by Cay | Problem 3 |
| 16 | Nemotron Hinglish fine-tunes (CPU speech candidates, not used): `smajji/nemotron-hinglish-v1` and `addyo07/nemotron-3.5-0.6b-hinglish` | Both cards: Apache-2.0 | [smajji card](https://huggingface.co/smajji/nemotron-hinglish-v1) (training data: SPGISpeech, IISc SPICOR, SPRING Hindi, Shrutilipi, UJS Hinglish); [addyo07 card](https://huggingface.co/addyo07/nemotron-3.5-0.6b-hinglish) (about 23,500 clips of `addyo07/noisy-hinglish-asr`) and that dataset's [data inventory](https://huggingface.co/datasets/addyo07/noisy-hinglish-asr/blob/main/handoff_2026-10-18/docs/data_inventory.md); [SPGISpeech terms](https://huggingface.co/datasets/kensho/spgispeech) | The weights' own grant allows it | Apache-2.0 and OpenMDW-1.1 notices (row 17) | smajji: SPGISpeech's terms allow academic research and internal use only and forbid derivative works; UJS Hinglish has no licence. addyo07: its training split's 14 sources sum to its 23,512 clips, and 8,601 of them are `youtube_harvest` clips whose source the inventory itself lists as unknown. addyo07's card names `nvidia/nemotron-3.5-asr-streaming-multilingual-0.6b` as its base, which does not resolve publicly; the dataset's sources file names `nvidia/nemotron-3.5-asr-streaming-0.6b` | Problem 5 |
| 17 | Nemotron 3.5 ASR streaming 0.6B, `nvidia/nemotron-3.5-asr-streaming-0.6b` (base of both fine-tunes) | OpenMDW-1.1 | [card](https://huggingface.co/nvidia/nemotron-3.5-asr-streaming-0.6b) (`openmdw-1.1`; Governing Terms section; says it is ready for commercial use); [OpenMDW-1.1 text](https://openmdw.ai/license/1-1/) | Yes | Keep a copy of the agreement and the copyright and origin notices; rights end if you bring a patent or copyright suit claiming the materials infringe (a counterclaim excepted); no field-of-use or revenue limits; no conditions on outputs; silent on how derivatives are licensed | A fine-tune may be published under terms of the trainer's choosing, keeping OpenMDW's notice | Not used (problem 5) |
| 18 | Visual C++ runtime DLLs, app-local (needed by `llama-server`, sherpa-onnx and ONNX Runtime; in the installer) | Microsoft Visual Studio 2022 licence, Distributable Code (proprietary) | [VS 2022 distributable code list](https://learn.microsoft.com/en-us/visualstudio/releases/2022/redistribution) (files under `VC\redist` may be copied and distributed unmodified with your program, by validly licensed Visual Studio users); [Redistribute Visual C++ files](https://learn.microsoft.com/en-us/cpp/windows/redistributing-visual-cpp-files) (app-local deployment is allowed; Microsoft recommends central deployment for servicing) | Yes, unmodified, by a licensed Visual Studio user | The Distributable Code section of the Visual Studio licence itself did not render (unverified); who holds the licence when a CI runner's Visual Studio copy supplies the DLLs is unverified | n/a | Conditions (problem 9) |
| 19 | NVIDIA CUDA runtime and cuBLAS (`cudart`, `cublas`, `cublasLt`; the CUDA backend for `llama-server`, NVIDIA PCs only) | NVIDIA CUDA Toolkit EULA (proprietary), page v13.4 | [CUDA EULA](https://docs.nvidia.com/cuda/eula/index.html), section 1.1.2 and Attachment A; [llama.cpp releases](https://github.com/ggml-org/llama.cpp/releases) | Allowed: Attachment A lists `cudart.dll`, `cublas.dll` and `cublasLt.dll` as distributable with your applications | The application must add material functionality; only the application may use the files; the distributor's terms must be consistent with the EULA; licensed only for systems with NVIDIA GPUs; proprietary, so outside SignPath's open-source rule. llama.cpp publishes `cudart-llama-bin-win-cuda-12.4-x64.zip` and `cudart-llama-bin-win-cuda-13.4-x64.zip` with each of the eight releases checked (b12015 to b12023); the file name carries no build number. Whether that zip includes NVIDIA's licence text is unverified | n/a | Problem 6 |
| 20 | NVIDIA cuDNN (only under the ONNX Runtime CUDA fallback for speech) | NVIDIA SDK licence (v. 22 Feb 2022) with the cuDNN supplement (proprietary) | [cuDNN licence](https://docs.nvidia.com/deeplearning/cudnn/latest/reference/eula.html) | Runtime `.dll` files may be distributed inside an application | As row 19; NVIDIA GPUs only; about 1 GB or more; no upstream Cay already uses publishes it for download | n/a | Problem 7 |
| 21 | llama.cpp `llama-server` and ggml (CPU build in the installer; Vulkan and CUDA builds downloaded) | MIT | [LICENSE](https://github.com/ggml-org/llama.cpp/blob/master/LICENSE) (MIT); [`licenses/`](https://github.com/ggml-org/llama.cpp/tree/master/licenses) holds `LICENSE-jsonhpp` (MIT) | Yes, unmodified upstream binaries | Keep both MIT notices; whether the Windows release zips carry them is unverified, so Cay ships them itself | n/a | OK |
| 22 | sherpa-onnx prebuilt Windows shared libraries (in `cay-stt`, in the installer) | Apache-2.0 | [LICENSE](https://github.com/k2-fsa/sherpa-onnx/blob/master/LICENSE) (Apache-2.0); its CMake build pulls kaldi-native-fbank, kaldi-decoder (which pulls kaldifst, with OpenFst, and Eigen; v2.0.1's own `cmake/eigen.cmake` fetches Eigen 5.0.1, primarily MPL-2.0 per its [COPYING.README](https://gitlab.com/libeigen/eigen/-/blob/5.0.1/COPYING.README)), simple-sentencepiece, utf8proc, nlohmann/json and, with speaker diarization on by default, hclust-cpp (the licence files other than Eigen's not read: unverified) | Yes, unmodified | Apache-2.0 text plus the bundled libraries' notices; if Eigen's code is in the DLLs, MPL-2.0 also requires telling recipients where its source is (whether it is: unverified); the release offers `no-tts` archives (for example `sherpa-onnx-v2.0.1-win-x64-shared-MD-Release-no-tts.tar.bz2`), and Cay needs no text-to-speech | n/a | OK |
| 23 | ONNX Runtime (`onnxruntime.dll` from sherpa-onnx's package) | MIT | [LICENSE](https://github.com/microsoft/onnxruntime/blob/main/LICENSE) (MIT) and [ThirdPartyNotices.txt](https://github.com/microsoft/onnxruntime/blob/main/ThirdPartyNotices.txt) | Yes | Ship both files | n/a | OK |
| 24 | DirectML (`DirectML.dll`, only if the speech model must run on ONNX Runtime's GPU path) | Microsoft DirectML licence (proprietary) | [NuGet Microsoft.AI.DirectML 1.15.4 licence](https://www.nuget.org/packages/Microsoft.AI.DirectML/1.15.4/license) | Allowed inside applications for Windows and Xbox | No stand-alone offering, no reverse engineering; proprietary, so outside SignPath's open-source rule | n/a | Problem 8 |
| 25 | Moonshine streaming models (English-only speech while gaming or while the GPU is busy, and on PCs without a usable GPU when the user does not allow Srota on the CPU; downloaded) | MIT | [LICENSE](https://github.com/moonshine-ai/moonshine/blob/main/LICENSE): every streaming model and every English model is MIT; only listed legacy non-English base and tiny models are non-commercial | Yes | Keep the MIT notice | Not trained by Cay | OK |
| 26 | Kitten TTS 2 Mini (Cay's voice, with its speakers, styles and English dictionary; downloaded on PCs with a usable GPU) | Apache-2.0 | [card](https://huggingface.co/KittenML/kitten-tts-2-mini) (`apache-2.0`), at revision `8e89ae2` | Yes; Cay downloads it from its makers and hosts nothing | Keep the licence with any copy | Not trained by Cay. Only its stock voices are used, never a clone of a person's | OK |

## Options and decision, per problem

### Problem 1: OpenSLR-104's ShareAlike and the weights of Srota and of Cay's speech fine-tune

Srota's card calls OpenSLR-104 CC BY 4.0, but OpenSLR's own page says CC BY-SA 4.0, and the dataset's
page is the source Cay follows. Whether trained weights are adapted material of their training data is
not settled law, and Creative Commons does not answer it. Under the strict reading, Srota's weights
and any fine-tune trained on OpenSLR-104 or started from Srota carry CC BY-SA 4.0 when shared. That
licence still allows free public redistribution, commercial use included, with attribution, so the
strict reading does not stop Srota shipping. A model is a separate file loaded at run time, not part
of Cay's program, so Cay's code stays Apache-2.0 either way.

1. **Comply with the strict reading at no cost** (recommended). Srota ships as published, as a
   downloaded file, with notices for its Apache-2.0 grant and for HiACC (CC BY 4.0) and OpenSLR-104
   (CC BY-SA 4.0). Any Cay speech fine-tune whose lineage includes OpenSLR-104 is published under
   CC BY-SA 4.0, keeping Qwen3-ASR's Apache-2.0 notice and crediting every dataset. Cost: none to
   users; anyone who republishes changed weights must keep CC BY-SA. Reversible: a future clean
   checkpoint can be published under Apache-2.0.
2. **Clean lineage for Cay's fine-tune**: start from base Qwen3-ASR-0.6B and leave OpenSLR-104 out,
   so the weights are Apache-2.0 with CC BY credits. Cost: at least one extra training run on free
   GPUs (est.) and none of the tutorial-domain data. Srota as published still ships until a clean
   checkpoint passes the speech accuracy bar.
3. **Swap Srota for the author's HiACC-only variant**
   ([`moorlee/qwen3-asr-0.6b-hinglish-hiacc-v1`](https://huggingface.co/moorlee/qwen3-asr-0.6b-hinglish-hiacc-v1),
   Apache-2.0, HiACC only per its card). Clean lineage, but every speech measurement has to be
   rerun, and its reported HiACC score is not a held-out-speaker score (Srota's card says HiACC's
   splits share speakers).

**Decision (decided by the maintainer, 2026-11-01): option 1.** Srota ships as published, crediting
both datasets; any Cay speech fine-tune with OpenSLR-104 or Srota in its lineage is published under
CC BY-SA 4.0; Cay's code stays Apache-2.0. It costs nothing, and it meets the strict reading.

### Problem 2: agarwalayushi/hinglish mixes sources Cay cannot use

The compilation's CC BY 4.0 label cannot relicense its sources, and its card says each source keeps
its own licence. The one code-switched conversational source in it, `ujs/hinglish-compressed`,
publishes no licence.

1. **Use only sources whose own licence is verified, taken from their original repositories, not
   from the compilation** (recommended): AI4Bharat Kathbath and Mann Ki Baat (CC BY 4.0). Spoken
   Tutorial audio is treated as CC BY-SA 4.0 (the site's own licence), the same as OpenSLR-104
   under problem 1. Common Voice and IndicTTS are added only after their current terms are read at
   Mozilla Data Collective and IIT Madras. Cost: no licensed conversational code-switched slice
   from this compilation, so the speech fine-tune's conversational data is HiACC's train split and
   synthetic commands.
2. **Filter the compilation by its `source` column**: rejected, because the column is described as a
   speaker or source identifier and its mapping to the source table is unverified.
3. **Use the compilation as labelled**: rejected; it includes unlicensed and withdrawn sources.

**Decision (proposed): option 1.**

### Problem 3: TEN VAD's extra conditions

Its licence adds field-of-use limits to Apache-2.0: no deployment that competes with Agora or enables
others to build applications, and deployment only for your own application's direct end users. An
open-source app that anyone may fork cannot promise that, and the licence is not OSI.

1. **Silero VAD v6 (MIT)** (recommended), already planned for the installer; Earshot, the other
   voice-detection candidate, has its licence read if the voice-detection measurements pick it.
2. Ship TEN VAD under its terms: rejected (not OSI, field-of-use limits, not passable to forks).

**Decision (proposed): option 1. TEN VAD is dropped as a candidate.**

### Problem 4: LFM2.5-1.2B's revenue condition

Cay itself earns nothing, but the LFM Open License withholds commercial-use rights from any entity
with 10 million USD or more in annual revenue. A person using Cay at work for such a company would
be outside the licence, and an Apache-2.0 app should not carry a hidden limit like that. The
licence is not OSI.

1. **Drop LFM2.5-1.2B as a CPU router alternate** (recommended); the remaining alternates are
   Qwen3.5-0.8B and, as the last fallback, numbered guesses from the top three skills.
2. Offer it as an opt-in download with its licence shown: rejected; it is not worth the support and
   notice burden for one alternate.

**Decision (proposed): option 1.**

### Problem 5: both Nemotron Hinglish fine-tunes have training data Cay cannot vouch for

Their weights are labelled Apache-2.0, but smajji's were trained on SPGISpeech, whose terms allow
research and internal use only and forbid derivative works, and on UJS Hinglish, which has no
licence. addyo07's were trained on 8,601 clips that its own inventory lists with an unknown source.
The base model (OpenMDW-1.1) is clean.

1. **Neither fine-tune ships; Srota is the only Hinglish model** (recommended). Hinglish (Srota) is
   the default. While a game runs or the GPU is busy, Cay switches to English-only Moonshine
   streaming (MIT, row 25) for that time, then back to Srota. On PCs without a usable GPU, Srota
   runs on the CPU at higher latency; the user allows or disallows that in setup and in Settings,
   and without it Cay uses Moonshine. No Nemotron model ships, neither fine-tune nor the base, and
   no CPU fine-tune job is added. Cost: English only while gaming or while the GPU is busy, and on
   PCs without a usable GPU when Srota on the CPU is not allowed.
2. **Score the clean OpenMDW base and, if it misses, train Cay's own Hinglish fine-tune of it on
   licence-verified public data**: not for v1. addyo07's baseline file reports 42.17% WER on 1,036
   HiACC clips for the base it names, `nvidia/nemotron-3.5-asr-streaming-multilingual-0.6b` (their
   measurement, unverified), and the option adds a training job.
3. **Ship addyo07's fine-tune with a notice**: rejected; about 37% of its training clips have no
   known source.
4. **Ship smajji's fine-tune**: rejected; its training data's terms forbid derivative works.

**Decision (decided by the maintainer, 2026-11-01): option 1.** Neither Nemotron fine-tune ships,
and Nemotron and its OpenMDW-1.1 base drop out of what Cay ships. Hinglish (Srota) is the default;
Cay is English-only (Moonshine) while gaming or while the GPU is busy; on PCs without a usable GPU,
Srota runs on the CPU if the user allows it in setup or Settings, and otherwise Cay uses English-only
Moonshine. No CPU fine-tune job is added.

### Problem 6: NVIDIA's CUDA runtime and cuBLAS DLLs

The EULA allows Cay to redistribute them inside an application. They are proprietary, though, so
they cannot go in a SignPath-signed artefact, and llama.cpp's runtime zips are too large for the
installer in any case (0.39 GB for CUDA 12.4 and 0.42 GB for CUDA 13.4, compressed, in b12023).

1. **Fetch them at first run, on NVIDIA PCs only, from llama.cpp's own release assets, pinned by
   release URL and SHA-256 together with the matching CUDA `llama-server` build** (recommended).
   Cay never hosts them, the setup screen labels the component as NVIDIA software under NVIDIA's
   CUDA EULA, and the pin must match the CUDA version of the `llama-server` build (12.4 or 13.4)
   from the same release.
2. **Cay mirrors and serves them itself**: allowed by Attachment A, since Cay adds material
   functionality and only its `llama-server` loads them. Cay would become the distributor and would
   have to carry NVIDIA's terms. This is kept as the fallback if llama.cpp stops publishing the zip.
3. **Put them in the installer**: rejected (proprietary inside a signed artefact, and size).

**Decision (proposed): option 1.**

### Problem 7: cuDNN under ONNX Runtime's CUDA fallback

It is redistributable inside an application but proprietary, about 1 GB or more, and no upstream Cay
already uses publishes it, so Cay would have to host it.

1. **Drop cuDNN: ONNX Runtime's GPU path for speech uses DirectML only** (recommended).
2. Host cuDNN as a Cay component: rejected (proprietary, size, Cay as distributor).

**Decision (proposed): option 1.**

### Problem 8: DirectML on ONNX Runtime's GPU path

If measurements move the speech model to ONNX Runtime's GPU path, Cay would replace the CPU
sherpa-onnx package in the installer with its DirectML build. `DirectML.dll` is under a proprietary
Microsoft licence (redistributable in Windows applications).

1. **Keep the installer on the CPU package and download the DirectML build at first run, pinned by
   hash, only when that path is chosen** (recommended).
2. Ship `DirectML.dll` in the installer and argue it is a Windows system library: rejected unless
   SignPath confirms in writing; it is a separately licensed redistributable, not the copy in
   System32.

**Decision (proposed): option 1.**

### Problem 9: Visual C++ runtime DLLs inside the signed installer

They are proprietary, but SignPath allows system libraries in signed packages (by GPLv3 section 1's
definition, which covers the runtime libraries that come with a compiler). The per-user, no-admin
install rules out Microsoft's redistributable package.

1. **Ship them app-local in the installer, unmodified, copied from a Visual Studio installation the
   maintainer holds a licence for and pinned by hash, and ask SignPath to confirm the system-library
   reading in the application** (recommended).
2. If SignPath does not accept them: download them at first run from Cay's own release assets
   (still Microsoft's terms, but outside the signed artefacts).

**Decision (proposed): option 1, with option 2 as the fallback.**

## Consequences

- **In the installer:** `cay.exe` and Cay's own helpers (Apache-2.0); `llama-server` with its CPU
  ggml (MIT); sherpa-onnx's `no-tts` shared libraries (Apache-2.0) with their `onnxruntime.dll`
  (MIT); Silero VAD v6 (MIT); Smart Turn v3.2 (BSD-2-Clause); IndicXlit as ONNX (MIT); the Visual
  C++ runtime DLLs (Microsoft distributable code, under the system-library reading). The installer
  carries no NVIDIA file, no DirectML file and no model under a non-OSI licence.
- **Downloaded by Cay's setup or Settings:** Qwen3-1.7B or Qwen3.5-2B and Qwen3-0.6B or Qwen3.5-0.8B
  (Apache-2.0);
  Srota (Apache-2.0 grant, with the dataset credits of problem 1); Kitten TTS 2 Mini (Apache-2.0); Qwen3-VL-2B-Instruct (Apache-2.0,
  optional); the Vulkan `llama-server` build (MIT); on NVIDIA PCs, the CUDA `llama-server` build and
  `cudart-llama-bin-win-cuda-*-x64.zip`, from llama.cpp's own releases (NVIDIA CUDA EULA); the
  DirectML ONNX Runtime build only if that path is chosen; English-only Moonshine streaming (MIT) for
  gaming and a busy GPU, and for PCs without a usable GPU when Srota on the CPU is not allowed
  (problem 5, decided).
- **Dropped:** TEN VAD, LFM2.5-1.2B, cuDNN, both published Nemotron Hinglish fine-tunes and their
  Nemotron base (OpenMDW-1.1; Srota covers Hinglish, problem 5), and the
  unlicensed or withdrawn sources of agarwalayushi/hinglish. Qwen2.5-VL-3B stays excluded: its
  [LICENSE](https://huggingface.co/Qwen/Qwen2.5-VL-3B-Instruct/blob/main/LICENSE) is the Qwen
  Research License (non-commercial purposes only).
- **Training:** Cay's speech fine-tune credits HiACC, OpenSLR-104, AI4Bharat's corpora and Indic
  Parler-TTS in its model card, and is published under CC BY-SA 4.0 while OpenSLR-104 or Srota is in
  its lineage. The router's merged LoRA (synthetic data only) is published under Apache-2.0, with
  Qwen's notice and a statement that the files were changed.
- **Mirroring:** Srota's mirror on Cay's own Hugging Face repo keeps the author's card and licence
  statement and adds the dataset credits.
- **THIRD_PARTY_NOTICES.md** lists every shipped or downloaded binary and model with its licence,
  source and how Cay delivers it, and states that third-party binaries ship as upstream built them,
  unsigned by Cay. The installer carries each licence's full text (Apache-2.0, MIT with each
  copyright line, BSD-2-Clause, ONNX Runtime's ThirdPartyNotices). Rows land as each component
  lands; this change adds the rows that need no open decision, plus Srota and Moonshine (problems 1
  and 5). The Visual C++ runtime and NVIDIA CUDA rows land when problems 9 and 6 are decided; once
  problem 6 is, the file also states that NVIDIA's CUDA DLLs are not in the installer and come from
  llama.cpp's releases on NVIDIA PCs only, under NVIDIA's EULA.
- **Must stay true:** a new model, dataset or native binary gets a row in this ADR's table, or in a
  later ADR, before it ships or trains; a component without an OSI licence never goes in a signed
  artefact unless SignPath confirms it is a system library.
- **Still unverified:** the Visual Studio licence's Distributable Code wording and whose licence
  covers a CI runner's copy; Common Voice's terms at Mozilla Data Collective; IndicTTS's licence
  PDF; the licence files of sherpa-onnx's bundled libraries, and whether Eigen's MPL-2.0 code is in
  its DLLs; whether llama.cpp's Windows zips,
  including the CUDA runtime zip, carry their licence texts; SignPath's reading of the Visual C++
  DLLs.

## Open questions

None beyond sign-off on the recommended option for each problem above that is not yet decided
(problems 2, 3, 4, 6, 7, 8 and 9).
