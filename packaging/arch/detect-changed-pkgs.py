#!/usr/bin/env python3
"""Detects which RageOS Arch packages must be rebuilt between two git revisions.

Uses Cargo workspace dependencies (`Cargo.toml` files via `tomllib`) to propagate
changes in shared crates (`rage-theme`, `rage-proto`, `rage-sys`, `rage-ui`)
to all dependent binary packages while leaving untouched apps and `rage-assets`
unmodified.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
import tomllib
from collections import defaultdict
from pathlib import Path

APP_SPLIT_PKGS = (
    "rage-files",
    "rage-store",
    "rage-terminal",
    "rage-settings",
    "rage-editor",
    "rage-calc",
    "rage-calendar",
    "rage-monitor",
    "rage-preview",
    "rage-screenshot",
    "rage-player",
    "rage-clock",
    "rage-disks",
)

ALL_RAGE_PKGS = (
    "rage-compositor",
    "rage-session",
    "rage-assets",
    "rage-installer",
    *APP_SPLIT_PKGS,
    "rage-apps",
    "rage-desktop",
)

ALL_KNOWN_PKGS = (*ALL_RAGE_PKGS, "yay-bin")

RUST_BINARY_PKGS = (
    "rage-compositor",
    "rage-session",
    "rage-installer",
    *APP_SPLIT_PKGS,
)

CRATE_TO_PACMAN_PKG = {
    "rage-compositor": "rage-compositor",
    "rage-session": "rage-session",
    "rage-daemons": "rage-session",
    "rage-greeter": "rage-session",
    "rage-installer": "rage-installer",
    **{app: app for app in APP_SPLIT_PKGS},
}


def run_git(root: Path, args: list[str], check: bool = True) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=root,
        capture_output=True,
        text=True,
        check=False,
    )
    if check and proc.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)} failed: {proc.stderr.strip()}")
    return proc.stdout


def load_workspace_graph(root: Path) -> tuple[dict[str, Path], dict[str, set[str]]]:
    """Returns (crate_name -> relative_dir, crate_name -> set of local reverse-dependent crates)."""
    ws_toml = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    members = ws_toml.get("workspace", {}).get("members", [])

    crate_dirs: dict[str, Path] = {}
    raw_deps: dict[str, set[str]] = {}
    for rel in members:
        manifest = root / rel / "Cargo.toml"
        data = tomllib.loads(manifest.read_text(encoding="utf-8"))
        name = data["package"]["name"]
        crate_dirs[name] = Path(rel)
        deps: set[str] = set()
        for section in ("dependencies", "dev-dependencies", "build-dependencies"):
            for dep_name in data.get(section, {}):
                deps.add(dep_name)
        raw_deps[name] = deps

    rev_deps: dict[str, set[str]] = defaultdict(set)
    for crate, deps in raw_deps.items():
        for dep in deps:
            if dep in crate_dirs:
                rev_deps[dep].add(crate)
    return crate_dirs, rev_deps


def transitive_dependent_crates(crate: str, rev_deps: dict[str, set[str]]) -> set[str]:
    visited = {crate}
    stack = [crate]
    while stack:
        cur = stack.pop()
        for nxt in rev_deps.get(cur, ()):
            if nxt not in visited:
                visited.add(nxt)
                stack.append(nxt)
    return visited


def find_previous_tag(root: Path, head_ref: str) -> str | None:
    tags_at_head = set(
        run_git(root, ["tag", "--points-at", head_ref], check=False).splitlines()
    )
    all_tags = run_git(
        root, ["tag", "--list", "v*", "--sort=-v:refname"], check=False
    ).splitlines()
    for tag in all_tags:
        if tag and tag not in tags_at_head:
            return tag
    return None


def parse_pkgbuild_changed_packages(
    root: Path, base_ref: str | None, head_ref: str
) -> set[str] | None:
    """Inspects `PKGBUILD` diff hunks, ignoring pure `pkgver=`/`pkgrel=` bumps.

    Returns:
      - empty set if only `pkgver=`/`pkgrel=` lines changed
      - specific package names if all functional changes lie strictly inside `package_<name>()`
      - `None` if shared top-level PKGBUILD logic (`build()`, `prepare()`, `_install_rage_app()`, etc.) changed
    """
    if not base_ref:
        return None
    diff_text = run_git(
        root,
        ["diff", "-U0", f"{base_ref}..{head_ref}", "--", "packaging/arch/PKGBUILD"],
        check=False,
    )
    if not diff_text.strip():
        return set()

    hunk_re = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")
    changed_new_lines: list[int] = []
    cur_new_line = 0
    in_hunk = False
    has_non_version_change = False

    for line in diff_text.splitlines():
        m = hunk_re.match(line)
        if m:
            in_hunk = True
            cur_new_line = int(m.group(1))
            continue
        if not in_hunk:
            continue
        if line.startswith(("+++", "---")):
            continue
        if line.startswith("+"):
            body = line[1:].strip()
            if not re.match(r"^(pkgver|pkgrel)=", body):
                has_non_version_change = True
                changed_new_lines.append(cur_new_line)
            cur_new_line += 1
        elif line.startswith("-"):
            body = line[1:].strip()
            if not re.match(r"^(pkgver|pkgrel)=", body):
                has_non_version_change = True
                changed_new_lines.append(max(cur_new_line, 1))
        else:
            cur_new_line += 1

    if not has_non_version_change:
        return set()

    pkgbuild_text = run_git(
        root, ["show", f"{head_ref}:packaging/arch/PKGBUILD"], check=False
    )
    if not pkgbuild_text:
        return None

    fn_ranges: list[tuple[int, int, str]] = []
    cur_pkg: str | None = None
    cur_start = 0
    for idx, line in enumerate(pkgbuild_text.splitlines(), start=1):
        fn_m = re.match(r"^package_(rage-[a-z0-9-]+)\(\)\s*\{", line)
        if fn_m:
            cur_pkg = fn_m.group(1)
            cur_start = idx
        elif cur_pkg and line.rstrip() == "}":
            fn_ranges.append((cur_start, idx, cur_pkg))
            cur_pkg = None

    affected: set[str] = set()
    for ln in changed_new_lines:
        matched = None
        for start, end, pkg_name in fn_ranges:
            if start <= ln <= end:
                matched = pkg_name
                break
        if not matched:
            return None
        affected.add(matched)
    return affected


def read_db_package_names(db_path: Path) -> set[str]:
    if not db_path.is_file():
        return set()
    proc = subprocess.run(
        ["tar", "-tf", str(db_path)],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return set()
    names: set[str] = set()
    for entry in proc.stdout.splitlines():
        if entry.endswith("/desc"):
            dirname = entry[:-5]
            if "-" in dirname:
                parts = dirname.rsplit("-", 2)
                if len(parts) == 3:
                    names.add(parts[0])
    return names


def detect_packages(
    root: Path,
    changed_files: list[str],
    base_ref: str | None = None,
    head_ref: str = "HEAD",
    existing_db: Path | None = None,
    pkgbuild_override: set[str] | None = None,
) -> tuple[list[str], list[str]]:
    crate_dirs, rev_deps = load_workspace_graph(root)
    dir_to_crate = {str(p).rstrip("/"): name for name, p in crate_dirs.items()}

    selected: set[str] = set()
    reasons: list[str] = []

    for rel in changed_files:
        norm = rel.strip().lstrip("./")
        if not norm:
            continue

        matched_crate = None
        for cdir, cname in dir_to_crate.items():
            if norm == cdir or norm.startswith(cdir + "/"):
                matched_crate = cname
                break
        if matched_crate:
            deps = transitive_dependent_crates(matched_crate, rev_deps)
            mapped = sorted(
                {CRATE_TO_PACMAN_PKG[c] for c in deps if c in CRATE_TO_PACMAN_PKG}
            )
            selected.update(mapped)
            reasons.append(f"{norm} -> crate {matched_crate} -> {mapped}")
            continue

        if norm == "assets" or norm.startswith("assets/"):
            selected.add("rage-assets")
            reasons.append(f"{norm} -> ['rage-assets']")
        elif norm.startswith("packaging/arch/yay-bin/"):
            selected.add("yay-bin")
            reasons.append(f"{norm} -> ['yay-bin']")
        elif norm.startswith("packaging/arch/polkit/") or norm in (
            "packaging/arch/session/rageos-portals.conf",
            "packaging/arch/session/rageos.portal",
            "packaging/arch/session/rage-daemons.service",
        ):
            selected.add("rage-session")
            reasons.append(f"{norm} -> ['rage-session']")
        elif norm.startswith("packaging/arch/session/"):
            selected.add("rage-compositor")
            reasons.append(f"{norm} -> ['rage-compositor']")
        elif norm.startswith("packaging/arch/tuning/"):
            selected.add("rage-desktop")
            reasons.append(f"{norm} -> ['rage-desktop']")
        elif norm in ("Cargo.toml", "Cargo.lock"):
            selected.update(RUST_BINARY_PKGS)
            reasons.append(f"{norm} -> all Rust binary packages")
        elif norm == "packaging/arch/PKGBUILD":
            pk_res = (
                pkgbuild_override
                if pkgbuild_override is not None
                else parse_pkgbuild_changed_packages(root, base_ref, head_ref)
            )
            if pk_res is None:
                selected.update(ALL_RAGE_PKGS)
                reasons.append("packaging/arch/PKGBUILD shared rules changed -> all RageOS packages")
            elif pk_res:
                selected.update(pk_res)
                reasons.append(f"packaging/arch/PKGBUILD package functions -> {sorted(pk_res)}")
            else:
                reasons.append("packaging/arch/PKGBUILD version-only bump (ignored)")

    if existing_db and existing_db.is_file():
        db_pkgs = read_db_package_names(existing_db)
        missing = [p for p in ALL_KNOWN_PKGS if p not in db_pkgs]
        if missing:
            selected.update(missing)
            reasons.append(f"missing from existing repo DB -> {missing}")
            if "rage-apps" in db_pkgs and any(app in missing for app in APP_SPLIT_PKGS):
                selected.add("rage-apps")
                reasons.append("split migration -> update rage-apps meta-package")

    ordered = [p for p in ALL_KNOWN_PKGS if p in selected]
    return ordered, reasons


def run_self_test(root: Path) -> None:
    # 1. Single app change -> only that app
    pkgs, _ = detect_packages(root, ["crates/apps/rage-store/src/backend.rs"])
    assert pkgs == ["rage-store"], f"expected ['rage-store'], got {pkgs}"

    # 2. Shared crate `rage-ui` -> all UI consumers (including rage-greeter in rage-session), not rage-assets or yay-bin
    pkgs_ui, _ = detect_packages(root, ["crates/rage-ui/src/canvas.rs"])
    assert "rage-compositor" in pkgs_ui and "rage-store" in pkgs_ui
    assert "rage-session" in pkgs_ui  # rage-greeter depends on rage-ui
    assert "rage-assets" not in pkgs_ui
    assert "yay-bin" not in pkgs_ui

    # 3. Shared crate `rage-theme` -> compositor + session (greeter) + all apps
    pkgs_theme, _ = detect_packages(root, ["crates/rage-theme/src/lib.rs"])
    assert set(RUST_BINARY_PKGS).issubset(set(pkgs_theme)), pkgs_theme
    assert "rage-assets" not in pkgs_theme

    # 4. Assets only -> only rage-assets
    pkgs_assets, _ = detect_packages(root, ["assets/cursors/default.svg"])
    assert pkgs_assets == ["rage-assets"], pkgs_assets

    # 4b. System tuning only -> only rage-desktop
    pkgs_tune, _ = detect_packages(root, ["packaging/arch/tuning/scx_loader.toml"])
    assert pkgs_tune == ["rage-desktop"], pkgs_tune

    # 5. Version-only PKGBUILD bump + README.md -> empty
    pkgs_noop, _ = detect_packages(
        root,
        ["README.md", "packaging/arch/PKGBUILD"],
        pkgbuild_override=set(),
    )
    assert pkgs_noop == [], pkgs_noop

    # 6. Historical tag check v0.1.3..v0.1.4 (only polkit_agent.rs + pkgver bump)
    if run_git(root, ["rev-parse", "--verify", "v0.1.3"], check=False).strip():
        files_14 = run_git(root, ["diff", "--name-only", "v0.1.3..v0.1.4"]).splitlines()
        pkgs_14, _ = detect_packages(root, files_14, base_ref="v0.1.3", head_ref="v0.1.4")
        assert pkgs_14 == ["rage-session"], f"v0.1.3..v0.1.4 expected ['rage-session'], got {pkgs_14}"

    print("detect-changed-pkgs.py self-tests passed!")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", help="Base git ref (defaults to latest v* tag before HEAD)")
    parser.add_argument("--head", default="HEAD", help="Target git ref (default: HEAD)")
    parser.add_argument("--existing-db", type=Path, help="Existing rageos.db.tar.zst path")
    parser.add_argument("--force-all", action="store_true", help="Output all 20 packages")
    parser.add_argument("--packages", help="Explicit comma/space-separated package override")
    parser.add_argument("--changed-files", nargs="*", help="Explicit changed file list (testing)")
    parser.add_argument("--self-test", action="store_true", help="Run built-in unit tests")
    args = parser.parse_args()

    root = Path(__file__).resolve().parents[2]
    if args.self_test:
        run_self_test(root)
        return 0

    if args.force_all:
        ordered = list(ALL_KNOWN_PKGS)
        print("force-all -> building all 20 packages", file=sys.stderr)
        print(" ".join(ordered))
        return 0

    if args.packages and args.packages.strip():
        raw = [tok for tok in re.split(r"[\s,]+", args.packages.strip()) if tok]
        unknown = [p for p in raw if p not in ALL_KNOWN_PKGS]
        if unknown:
            print(f"Unknown package(s): {' '.join(unknown)}", file=sys.stderr)
            return 2
        ordered = [p for p in ALL_KNOWN_PKGS if p in raw]
        print(f"manual override -> {ordered}", file=sys.stderr)
        print(" ".join(ordered))
        return 0

    if args.changed_files is not None:
        base_ref = args.base
        changed = args.changed_files
    else:
        base_ref = args.base or find_previous_tag(root, args.head)
        if not base_ref:
            print("No previous v* tag found -> building all 20 packages", file=sys.stderr)
            print(" ".join(ALL_KNOWN_PKGS))
            return 0
        changed = run_git(
            root, ["diff", "--name-only", f"{base_ref}..{args.head}"]
        ).splitlines()

    ordered, reasons = detect_packages(
        root,
        changed,
        base_ref=base_ref,
        head_ref=args.head,
        existing_db=args.existing_db,
    )
    for r in reasons:
        print(f"  [detect] {r}", file=sys.stderr)
    print(f"Selected ({len(ordered)}): {' '.join(ordered)}", file=sys.stderr)
    print(" ".join(ordered))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
