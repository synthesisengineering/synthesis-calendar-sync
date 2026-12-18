"""Prepare the optional offline edition from immutable upstream data.

Verify every file before making it available to a packager. Never execute a
download, including model-specific tokenizer code. The runtime independently
checks the signed manifest and both digests before using this directory.
"""

import argparse
import hashlib
import shutil
import tempfile
import urllib.request
from pathlib import Path
from urllib.parse import urlsplit

HERE = Path(__file__).resolve().parent
FOLDER = "smollm2-135m-12fd25f7"
MANIFEST = HERE.parent / "crates/cli/src/service/calendar-model.txt"
BASE = "https://huggingface.co/HuggingFaceTB/SmolLM2-135M-Instruct"
REVISION = "12fd25f77366fa6b3b4b768ec3050bf629380bac"


def entries():
    name, license_id, origin, *lines = MANIFEST.read_text().splitlines()
    if (name, license_id, origin) != ("SmolLM2-135M-Instruct", "Apache-2.0", REVISION):
        raise ValueError("Unexpected offline model version")
    parsed = [row.split() for row in lines]
    if [row[-1] for row in parsed] != ["tokenizer.json", "model.safetensors"]:
        raise ValueError("Unexpected offline model contents")
    return [(int(size), digest, file) for size, digest, file in parsed]


def verify(root):
    for size, digest, file in entries():
        target = root / file
        if (
            target.is_symlink()
            or not target.is_file()
            or target.stat().st_size != size
            or hashlib.sha256(target.read_bytes()).hexdigest() != digest
        ):
            raise ValueError("The offline model is damaged or incomplete")


def include(binary, dest):
    origin = binary / FOLDER
    if not origin.exists():
        return
    if origin.is_symlink() or not origin.is_dir():
        raise ValueError("Unexpected model directory")
    verify(origin)
    folder = dest / FOLDER
    folder.mkdir()
    for name in ("model.safetensors", "tokenizer.json", "NOTICE.txt"):
        shutil.copyfile(origin / name, folder / name)
    verify(folder)


def prepare(binary, source):
    dest = binary / FOLDER
    if dest.exists() or dest.is_symlink():
        if dest.is_symlink() or not dest.is_dir():
            raise ValueError("Unexpected offline model destination")
        verify(dest)
        return
    with tempfile.TemporaryDirectory(dir=binary) as temp:
        stage = Path(temp) / FOLDER
        stage.mkdir()
        for size, _, file in entries():
            if source:
                shutil.copyfile(source / file, stage / file)
            else:
                url = f"{BASE}/resolve/{REVISION}/{file}"
                with urllib.request.urlopen(url, timeout=120) as response:
                    parts = urlsplit(response.url)
                    host = parts.hostname or ""
                    if parts.scheme != "https" or not (
                        host == "huggingface.co"
                        or host.endswith((".hf.co", ".huggingface.co"))
                    ):
                        raise ValueError("Unrecognized model source")
                    with (stage / file).open("xb") as out:
                        left = size
                        while left:
                            data = response.read(min(left, 1024 * 1024))
                            if not data:
                                raise ValueError("Short model download")
                            left -= out.write(data)
                        if response.read(1):
                            raise ValueError("Oversize model download")
        verify(stage)
        notice = f"SmolLM2-135M-Instruct by Hugging Face. Original data, no modifications.\n{BASE}/tree/{REVISION}\nApache License 2.0\n\n"
        notice += (HERE.parent / "LICENSE").read_text(encoding="utf-8")
        (stage / "NOTICE.txt").write_text(notice, encoding="utf-8")
        stage.rename(dest)
        verify(dest)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", required=True, type=Path)
    parser.add_argument("--source", type=Path)
    args = parser.parse_args()
    prepare(args.bin_dir.resolve(strict=True), args.source)
    print("Verified offline language model and tokenizer.")
