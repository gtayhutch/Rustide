"""Check the exact native package selection before Cargo executes build code."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
DESKTOP = ROOT / "crates/desktop"
LOCK = "4bc43513ef18d0ca8237e080e5675241f64fe7e3fc6df68e37111da4b3d83826"
WINDOWS = "x86_64-pc-windows-msvc"
EDITOR = "rustide-editor 0.1.0"
APP = "rustide-desktop 0.0.0"
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"


def require(ok, message):
    if not ok:
        raise SystemExit("Review required: " + message)


def run(*args):
    return subprocess.check_output(args, cwd=ROOT, encoding="utf-8")


def check_tree(host, expected, *selection):
    # Metadata unifies features across members and includes inactive packages.
    # Use the selected build's tree, including dev, build and host dependencies.
    tree = run("cargo", "tree", "--color", "never", "--locked", "--offline", "--target", host,
               "--edges", "normal,build,dev", "--prefix", "none",
               "--format", "{p}|{f}", *selection)
    seen = set()
    for line in tree.splitlines():
        row = re.fullmatch(r"([\w-]+) v(\S+)(?: \(.*\))?\|(\S*)(?: \(\*\))?", line)
        require(row, "unknown cargo tree format")
        key = f"{row[1]} {row[2]}"
        features = set(row[3].split(",")) if row[3] else set()
        require(expected.get(key) == features, f"unexpected package or features for {key}")
        seen.add(key)
    require(seen == expected.keys(), f"incomplete graph for {selection}")
    print(host, selection or "default members", len(seen), "packages verified")


def check_editor(host, packages):
    default = {EDITOR: {"default", "local-files"}}
    if host == WINDOWS:
        default.update({
            "winapi-util 0.1.11": set(),
            "windows-link 0.2.1": set(),
            "windows-sys 0.61.2": {
                "Win32", "Win32_Foundation", "Win32_Storage", "Win32_Storage_FileSystem",
                "Win32_System", "Win32_System_Console", "Win32_System_SystemInformation", "default",
            },
        })
    for key in default:
        kinds = {kind for target in packages[key]["targets"] for kind in target["kind"]}
        require(kinds <= {"lib", "example", "test"}, f"editor target in {key}")
    check_tree(host, default)
    check_tree(host, default, "-p", "rustide-editor")
    check_tree(host, {EDITOR: set()}, "-p", "rustide-editor", "--no-default-features")


def check_desktop(host, packages, record, compiler):
    require(host == WINDOWS == record["target"], "desktop host")
    require("release: " + record["rust"] in compiler, "desktop compiler")
    manifest = (DESKTOP / "windows.manifest").read_bytes()
    require(hashlib.sha256(manifest).hexdigest() ==
            "0bc8e6601fc9cde27676ab4e73ee10f16acc442338dea7f51da8c64150c2b92a",
            "Windows manifest")
    dependencies = packages[APP]["dependencies"]
    require(all(not d["uses_default_features"] and d["kind"] is None for d in dependencies),
            "desktop dependency defaults or kind")
    direct = {d["name"]: sorted(d["features"]) for d in dependencies if d["source"]}
    require(direct == record["direct_features"], "desktop direct features")
    require(all(d["target"] == WINDOWS and d["req"].startswith("=")
                for d in dependencies if d["source"]), "desktop dependency target or pin")
    expected = {APP: set(), EDITOR: {"local-files"}}
    for p in record["registry_packages"]:
        key = p["name"] + " " + p["version"]
        require(key in packages and packages[key]["license"] == p["license"], key)
        expected[key] = set(p.get("features", []))
    check_tree(host, expected, "-p", "rustide-desktop")
    for kind, field in [("custom-build", "build_scripts_read"), ("proc-macro", "macros_reviewed")]:
        actual = {"rustide-desktop" if k == APP else k for k in expected
                  if any(kind in t["kind"] for t in packages[k]["targets"])}
        require(actual == record[field].keys(), kind + " inventory")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host")
    parser.add_argument("--desktop", action="store_true")
    args = parser.parse_args()
    compiler = run("rustc", "-vV").splitlines()
    require("host: " + args.host in compiler, "compiler host")
    record = json.loads((DESKTOP / "admission.json").read_text(encoding="utf-8"))
    require(hashlib.sha256((ROOT / "Cargo.lock").read_bytes()).hexdigest() ==
            LOCK == record["lockfile_sha256"], "workspace lockfile")

    # Only metadata may fetch the locked sources. All subsequent steps run offline.
    graph = json.loads(run("cargo", "metadata", "--format-version", "1", "--locked",
                           "--filter-platform", args.host))
    packages = {p["name"] + " " + p["version"]: p for p in graph["packages"]}
    require(len(packages) == len(graph["packages"]), "ambiguous package source")
    require(set(graph["workspace_members"]) == {packages[EDITOR]["id"], packages[APP]["id"]},
            "workspace members")
    require(graph["workspace_default_members"] == [packages[EDITOR]["id"]], "default members")
    for key, package in packages.items():
        if key in (EDITOR, APP):
            folder = "editor" if key == EDITOR else "desktop"
            require(package["source"] is None and Path(package["manifest_path"]) ==
                    ROOT / "crates" / folder / "Cargo.toml", "local package " + key)
        else:
            require(package["source"] == REGISTRY, "unreviewed source for " + key)
    if args.desktop:
        check_desktop(args.host, packages, record, compiler)
    else:
        check_editor(args.host, packages)


if __name__ == "__main__":
    main()
