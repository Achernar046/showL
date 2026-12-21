"""Packs horizon-mod/ into achernar_lyrics.hmod and installs the helper exe where the mod looks for it.

Run `cargo build --release -p lyrics-desktop` first.
"""
import os
import pathlib
import shutil
import zipfile

root = pathlib.Path(__file__).resolve().parent.parent
mod = root / "horizon-mod"
files = [mod / "horizon-mod.toml", mod / "Cargo.toml", mod / "Cargo.lock", *sorted((mod / "src").rglob("*.rs"))]
with zipfile.ZipFile(root / "achernar_lyrics.hmod", "w", zipfile.ZIP_DEFLATED) as z:
    for f in files:
        z.write(f, f.relative_to(mod).as_posix())
print("packed", root / "achernar_lyrics.hmod")

helper = pathlib.Path(os.environ["APPDATA"], "achernar", "AchernarLyrics", "lyrics-desktop.exe")
helper.parent.mkdir(parents=True, exist_ok=True)
shutil.copy2(root / "target" / "release" / "lyrics-desktop.exe", helper)
print("helper installed to", helper)
