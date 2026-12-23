#!/usr/bin/env python3
"""Print the CHANGELOG.md section of one version. It is the text of the GitHub release."""
import argparse
from pathlib import Path

p = argparse.ArgumentParser(description=__doc__)
p.add_argument("version", help="as in Cargo.toml, for example 1.3.7")
p.add_argument("--changelog", type=Path, default=Path(__file__).resolve().parents[1] / "CHANGELOG.md")
a = p.parse_args()
heading = f"## {a.version}"
lines = a.changelog.read_text(encoding="utf-8").splitlines()
if lines.count(heading) != 1:
    raise SystemExit(f"{a.changelog.name} needs exactly one section with the heading '{heading}'")
section = lines[lines.index(heading) + 1:]
end = next((i for i, line in enumerate(section) if line.startswith("## ")), len(section))
notes = "\n".join(section[:end]).strip()
if not notes:
    raise SystemExit(f"The section '{heading}' in {a.changelog.name} is empty")
print(notes)
