"""Shared crates.io publishability gate for CI and release workflows.

Inspects Cargo.lock for any git dependency (a package whose ``source`` starts
with ``git+``). When one is present, crates.io packaging and publishing cannot
succeed, so CI skips ``cargo publish --dry-run`` and ``release.yml`` skips
``.crate`` packaging, ``.crate`` checksumming, and the ``crates`` publish job
while keeping wheels, Python sdist, GitHub Release, and PyPI unaffected.
"""
from __future__ import annotations

import argparse
from pathlib import Path
import sys
import tomllib

SKIP_WARNING = "::warning::crates.io publish skipped: git dependency (see #70)"


def git_dependencies(lockfile: Path) -> list[tuple[str, str]]:
    """Return sorted ``(name, source)`` pairs for packages with a ``git+`` source."""
    data = tomllib.loads(lockfile.read_text(encoding="utf-8"))
    found: list[tuple[str, str]] = []
    for pkg in data.get("package", ()):
        source = pkg.get("source")
        if isinstance(source, str) and source.startswith("git+"):
            found.append((str(pkg.get("name", "<unknown>")), source))
    return sorted(set(found))


def is_crates_publishable(lockfile: Path) -> tuple[bool, list[tuple[str, str]]]:
    deps = git_dependencies(lockfile)
    return (not deps), deps


def write_github_output(path: Path, publishable: bool) -> None:
    has_git = "false" if publishable else "true"
    can_publish = "true" if publishable else "false"
    with path.open("a", encoding="utf-8", newline="\n") as fh:
        fh.write(f"has_git_deps={has_git}\n")
        fh.write(f"crates_publishable={can_publish}\n")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--lockfile",
        type=Path,
        default=Path("Cargo.lock"),
        help="Path to Cargo.lock (default: Cargo.lock)",
    )
    parser.add_argument(
        "--github-output",
        type=Path,
        default=None,
        help="Append has_git_deps and crates_publishable outputs to this file",
    )
    parser.add_argument(
        "--warn",
        action="store_true",
        help="Emit the GitHub Actions ::warning:: annotation when git dependencies are found",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Exit 1 when git dependencies are found (default when --github-output is omitted)",
    )
    args = parser.parse_args(argv)

    publishable, deps = is_crates_publishable(args.lockfile)
    if args.github_output is not None:
        write_github_output(args.github_output, publishable)
    if not publishable:
        if args.warn:
            print(SKIP_WARNING, flush=True)
        for name, source in deps:
            print(f"git dependency blocks crates.io: {name} ({source})", file=sys.stderr)
        if args.check or args.github_output is None:
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
