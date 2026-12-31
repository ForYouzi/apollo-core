#!/usr/bin/env python3
"""Finds what nothing in apc uses. A public item of a library never counts as unused, so this makes the
library, the program and ghostty-vt one program, in target/dead-code, and lets rustc look at that.

    python3 scripts/dead-code.py [--target <triple>]     run it after clippy: it takes the same built dependencies
"""
import os, pathlib, re, shutil, subprocess, sys

root = pathlib.Path(__file__).resolve().parent.parent
target = root / os.environ.get("CARGO_TARGET_DIR", "target")
work = root / "target/dead-code"
shutil.rmtree(work, ignore_errors=True)
core = work / "crates/apollo-core"
shutil.copytree(root / "crates/apollo-core", core, ignore=shutil.ignore_patterns("tests", "THIRD-PARTY-NOTICES"))
shutil.copytree(root / "crates/ghostty-vt/src", core / "src/ghostty_vt")
shutil.copytree(root / "distribution", work / "distribution")
shutil.copy(root / "Cargo.toml", work)
shutil.copy(root / "Cargo.lock", work)  # cargo leaves out what the other crates need
(core / "THIRD-PARTY-NOTICES").touch()
(core / "src/ghostty_vt/lib.rs").rename(core / "src/ghostty_vt/mod.rs")
for path in core.glob("src/**/*.rs"):
    text = path.read_text(encoding="utf-8")
    if "ghostty_vt" in path.parts:
        text = text.replace("crate::", "crate::ghostty_vt::")
    else:
        text = re.sub(r"(?<!:)\bghostty_vt::", "crate::ghostty_vt::", text)
    path.write_text(text, encoding="utf-8")
library, program = ((core / "src" / name).read_text(encoding="utf-8") for name in ["lib.rs", "main.rs"])
(core / "src/lib.rs").unlink()
program = program.replace("apollo_core::", "")
(core / "src/main.rs").write_text(
    "#![deny(dead_code)]\n#![allow(unused_imports)]\nmod ghostty_vt;\n" + library.replace("pub mod ", "mod ") + program,
    encoding="utf-8",
)
manifest = (core / "Cargo.toml").read_text(encoding="utf-8")
manifest = manifest.replace('ghostty-vt = { path = "../ghostty-vt" }\n', "")
# A crate that others use too: it is taken from where it is.
manifest = manifest.replace('path = "../apollo-agents"', f'path = "{(root / "crates/apollo-agents").as_posix()}"')
# The features tests need too, as clippy --all-targets built them.
manifest = manifest.replace("[dev-dependencies]", "[target.'cfg(all())'.dependencies]")
(core / "Cargo.toml").write_text(manifest, encoding="utf-8")
env = {**os.environ, "CARGO_TARGET_DIR": str(target), "GHOSTTY_VERSION": "0", "GHOSTTY_COMMIT": "0"}
check = ["cargo", "check", "--offline", "-q", "--bins", *sys.argv[1:]]
sys.exit(subprocess.run(check, cwd=work, env=env).returncode)
