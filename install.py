#!/usr/bin/env python3
"""ChillJinn model installer — fetches Qwen2.5 Coder GGUF.

Build-time tool only. The runtime (Rust daemon) never needs Python.

Usage:
    pip install huggingface_hub
    pip install platformdirs

    python install.py                          # 1.5b q4_k_m -> ~/.local/share/chilljinn/models
    python install.py --size 0.5b --quant q4_k_m

HF_XET_HIGH_PERFORMANCE=1 python install.py
"""

import argparse
import sys
from platformdirs import user_data_dir
from pathlib import Path
from huggingface_hub import snapshot_download

SIZES = ["0.5b", "1.5b", "3b", "7b", "14b", "32b"]
QUANTS = ["q4_k_m", "q5_k_m", "q6_k", "q8_0"]
DEFAULT_DIR = Path(user_data_dir("chilljinn")) / "models"


def hf_repo(size: str) -> str:
    # Official Qwen GGUF repos, e.g. Qwen/Qwen2.5-Coder-7B-Instruct-GGUF
    return f"Qwen/Qwen2.5-Coder-{size.upper().replace('B', 'B')}-Instruct-GGUF"


def download_hf(size: str, quant: str, dest: Path) -> Path:

    repo = hf_repo(size)
    # Official repos split files >4GB into shards:
    #   qwen2.5-coder-7b-instruct-q4_k_m-00001-of-00002.gguf
    # llama.cpp loads split GGUFs when pointed at the first shard,
    # so we grab every shard matching the quant.
    pattern = f"*{quant}*.gguf"
    print(f"[hf] {repo} :: {pattern}")

    snapshot_download(
        repo_id=repo,
        allow_patterns=[pattern],
        local_dir=dest,
        # resumable by default; re-running continues a partial download
    )

    shards = sorted(dest.rglob(f"*{quant}*.gguf"))
    if not shards:
        sys.exit(f"error: no files matched '{pattern}' in {repo}")
    return shards[0]  # first shard is the load target


def main() -> None:
    ap = argparse.ArgumentParser(description="Fetch Qwen2.5 Coder GGUF")
    ap.add_argument("--size", choices=SIZES, default="1.5b")
    ap.add_argument("--quant", choices=QUANTS, default="q4_k_m")
    ap.add_argument("--dest", type=Path, default=DEFAULT_DIR)
    args = ap.parse_args()

    args.dest.mkdir(parents=True, exist_ok=True)

    model_path = None
    if model_path is None:
        model_path = download_hf(args.size, args.quant, args.dest)

    # Write a pointer file the Rust daemon reads at startup — keeps the
    # daemon config-free and lets this script stay the single source of truth.
    pointer = args.dest / "current_model"
    pointer.write_text(str(model_path.resolve()))

    print(f"\nmodel : {model_path}")
    print(f"pointer: {pointer}")
    print("done — the Rust daemon reads 'current_model' to locate the GGUF.")


if __name__ == "__main__":
    main()
