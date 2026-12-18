#!/usr/bin/env python3
"""Refresh LICENSES/Cargo.txt and the Rust standard library notices for a release."""
import argparse
from collections import defaultdict
from hashlib import sha256
import json
from pathlib import Path
import re
import subprocess
from xml.etree import ElementTree

NOTICE_FILE = re.compile(r"^(?:licen[cs]es?|unlicense|copying|copyright|notices?|authors)(?:$|[._-])", re.I)
COPYRIGHT_COMMENT = re.compile(r"^(?://(?![/!])[^\n]*\n?)+|^/\*\s*Copyright\b.*?\*/", re.M | re.S | re.I)
COPYRIGHT_LINE = re.compile(r"^(?://|/\*)\s*Copyright\s+(?!notice\b)", re.I | re.M)
LINUX_TARGETS = ("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu")

# These crate archives omit notices that are available in the original repositories.
# Pin the substitutions so a dependency update gets a fresh review.
BINDINGS = {
    ("gtk-layer-shell", "0.8.2"): "67edd0df984e2d86a952ef9fd7bfeeb6c3b7440f",
    ("gtk-layer-shell-sys", "0.7.2"): "9931b887a80bc8a9f59c3dbab96cbf17881758c7",
}
YAML_REVISION = "2c891fc7a770e8ba2fec34fc6b545c672beb37e6"


def collect_notices(package, output):
    root = Path(package["manifest_path"]).parent
    entries = {}
    paths = root.rglob("*") if package["source"] else root.iterdir()
    for path in paths:
        if not path.is_file():
            continue
        relative = path.relative_to(root)
        # ReLib commits its own generated LICENSES/Cargo.txt for its development lockfile.
        # When an app depends on reko-lib via Git, exclude that inventory so app notices
        # do not embed ReLib's separate dependency versions and nested notice IDs, while
        # still keeping LICENSE, native library notices, and credit files in LICENSES/.
        if (
            package["name"] == "reko-lib"
            and (package["source"] or "").startswith("git+")
            and relative == Path("LICENSES/Cargo.txt")
        ):
            continue
        if NOTICE_FILE.match(path.name) or "licenses" in [p.lower() for p in relative.parts[:-1]]:
            entries[str(relative)] = path.read_text()
        elif path.suffix == ".xml" and package["name"].startswith("wayland-"):
            content = path.read_text()
            if "<copyright>" in content:
                for i, block in enumerate(ElementTree.fromstring(content).iter("copyright"), 1):
                    entries[f"{relative} (protocol notice {i})"] = "".join(block.itertext()).strip()
        elif path.suffix == ".rs" and relative.parts[0] == "src":
            content = path.read_text()
            if "copyright" in content.lower():
                for comment in COPYRIGHT_COMMENT.finditer(content):
                    if COPYRIGHT_LINE.search(comment[0]):
                        line = content.count("\n", 0, comment.start()) + 1
                        entries[f"{relative}, line {line}"] = comment[0].strip()
    if package["license_file"]:
        path = root / package["license_file"]
        entries[str(path.relative_to(root))] = path.read_text()

    key = (package["name"], package["version"])
    if key in BINDINGS:
        revision = json.loads((root / ".cargo_vcs_info.json").read_text())["git"]["sha1"]
        if revision != BINDINGS[key]:
            raise ValueError(f"Review the upstream license for {key} at {revision}")
        source = f"https://github.com/pentamassiv/gtk-layer-shell-gir/blob/{revision}/LICENSE.txt"
        entries[source] = (output / "gtk-layer-shell-gir-MIT.txt").read_text()
    if package["name"] == "libyaml-rs":
        if YAML_REVISION not in (root / "README.md").read_text():
            raise ValueError("Check the original LibYAML revision for this translation")
        source = f"https://github.com/yaml/libyaml/blob/{YAML_REVISION}/License"
        entries[source] = (output / "LibYAML-MIT.txt").read_text()

    if not any(NOTICE_FILE.match(Path(name).name) for name in entries):
        raise ValueError(f"Missing upstream license file for {key}")
    return entries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path, help="directory containing Cargo.toml")
    parser.add_argument("--target", action="append", help="Rust target triple (repeatable)")
    args = parser.parse_args()
    project = args.project.resolve()
    output = project / "LICENSES"
    targets = args.target or LINUX_TARGETS
    packages = {}
    for target in targets:
        metadata = json.loads(subprocess.check_output([
            "cargo", "metadata", "--locked", "--format-version", "1",
            "--all-features", "--filter-platform", target,
        ], cwd=project))
        root_id = metadata["resolve"]["root"]
        for package in metadata["packages"]:
            if package["id"] == root_id:
                application = package
            else:
                packages[package["id"]] = package

    index = [f"Cargo dependency notices for {application['name']} {application['version']}",
             "", "Targets: " + ", ".join(targets),
             "Includes build dependencies and all optional features in this resolution.",
             "The package license expressions preserve upstream license choices.",
             "References identify full upstream texts in the second part of this file.", ""]
    binary = any("bin" in target["kind"] for target in application["targets"])
    if binary:
        rustc = subprocess.check_output(["rustc", "-V"], cwd=project, text=True).strip()
        sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], cwd=project, text=True).strip()
        std = Path(sysroot) / "share/doc/rust/COPYRIGHT-library.html"
        if not std.is_file() and Path(sysroot) == Path("/usr"):
            std = Path("/usr/share/licenses/rust/COPYRIGHT-library.html.rustc")
        runtime_notice = std.read_bytes()

    texts = {}
    for package in sorted(packages.values(), key=lambda p: (p["name"], p["version"], p["source"] or "")):
        index.append(f"{package['name']} {package['version']}  |  {package['license'] or 'see license file'}")
        source = package["source"] or "local source"
        if source.startswith("registry+"):
            source = f"https://crates.io/crates/{package['name']}/{package['version']}"
        index.append("  " + source)
        if package["authors"]:
            index.append("  Authors (Cargo.toml): " + ", ".join(package["authors"]))
        references = defaultdict(list)
        for label, notice in sorted(collect_notices(package, output).items()):
            notice = notice.rstrip() + "\n"
            identifier = sha256(notice.encode()).hexdigest()[:12]
            if texts.setdefault(identifier, notice) != notice:
                raise ValueError("Notice reference collision")
            references[identifier].append(label)
        for identifier, labels in references.items():
            index.append(f"  [{identifier}] " + ", ".join(labels))
        index.append("")

    sections = [f"===== [{identifier}] =====\n{notice}" for identifier, notice in sorted(texts.items())]
    output.mkdir(exist_ok=True)
    (output / "Cargo.txt").write_text("\n".join(index) + "\n" + "\n".join(sections))
    if binary:
        (output / "Rust-standard-library.html").write_bytes(runtime_notice)
        (output / "Rust-version.txt").write_text(rustc + "\n")


if __name__ == "__main__":
    main()
