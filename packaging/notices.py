"""Prints THIRD-PARTY-NOTICES.txt for a release: the licenses of what the
binary is built from, as found in the sources. Chromium's own notices are
in CREDITS.html, which ships next to it.

Usage: python3 packaging/notices.py <cef dir> > THIRD-PARTY-NOTICES.txt
"""

import json
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
LICENSE_PREFIXES = ("license", "licence", "copying", "notice", "unlicense")


def cef_license(cef_dir):
    """CEF's BSD license, from the comment heading its headers."""
    lines = []
    for line in (cef_dir / "include" / "cef_base.h").read_text().splitlines():
        if not line.startswith("//"):
            break
        lines.append(line[2:].removeprefix(" "))
    return "\n".join(lines).strip()


def crates():
    """Crates linked into the binary: the root's normal dependencies, on Linux."""
    metadata = json.loads(
        subprocess.check_output(
            [
                "cargo", "metadata", "--format-version", "1", "--locked",
                "--filter-platform", "x86_64-unknown-linux-gnu",
            ],
            cwd=ROOT,
        )
    )
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    root = metadata["resolve"]["root"]
    seen, todo = set(), [root]
    while todo:
        for dep in nodes[todo.pop()]["deps"]:
            normal = any(kind["kind"] is None for kind in dep["dep_kinds"])
            if normal and dep["pkg"] not in seen:
                seen.add(dep["pkg"])
                todo.append(dep["pkg"])
    return sorted((packages[id] for id in seen), key=lambda p: (p["name"], p["version"]))


def license_files(package):
    folder = pathlib.Path(package["manifest_path"]).parent
    return sorted(
        path for path in folder.iterdir()
        if path.is_file() and path.name.lower().startswith(LICENSE_PREFIXES)
    )


def main():
    cef_dir = pathlib.Path(sys.argv[1])
    out = []
    out.append("cllpse-browser includes the third-party software listed here.\n")
    out.append("Chromium's notices, for the code in libcef.so, are in CREDITS.html.\n")
    out.append("\n" + "=" * 78 + "\nChromium Embedded Framework (CEF)\n" + "=" * 78 + "\n\n")
    out.append(cef_license(cef_dir) + "\n")
    out.append(
        "\n" + "=" * 78 + "\nMaterial Symbols (the toolbar's icons)\n" + "=" * 78 + "\n\n"
        "Copyright Google LLC. Licensed under the Apache License, Version 2.0;\n"
        "its text is among the license texts below.\n"
    )

    # Crates sharing a license text are listed together, under one copy of it.
    by_text, unfiled = {}, []
    for package in crates():
        label = f"{package['name']} {package['version']} ({package.get('license') or 'no license given'})"
        files = license_files(package)
        if not files:
            unfiled.append(label)
        for path in files:
            text = path.read_text(errors="replace").strip()
            by_text.setdefault(text, []).append(label)

    out.append("\n" + "=" * 78 + "\nRust crates\n" + "=" * 78 + "\n")
    for text, labels in sorted(by_text.items(), key=lambda item: item[1][0]):
        out.append("\n" + "-" * 78 + "\n")
        out.append("".join(f"{label}\n" for label in sorted(set(labels))))
        out.append("-" * 78 + "\n\n" + text + "\n")
    if unfiled:
        out.append("\n" + "-" * 78 + "\n")
        out.append("These crates ship no license file; their licenses are as named:\n")
        out.append("-" * 78 + "\n\n")
        out.append("".join(f"{label}\n" for label in unfiled))
    sys.stdout.write("".join(out))


main()
