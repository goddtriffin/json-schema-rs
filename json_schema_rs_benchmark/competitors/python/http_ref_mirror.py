"""Lay a fixture's resource documents out the way datamodel-code-generator reads remote `$ref`s.

datamodel-code-generator takes no extra documents; its `--http-local-ref-path <dir>` instead
resolves each http(s) `$ref` from `<dir>/<host>/<path>` rather than fetching it. This copies
every resource to the place its root `$id` (`id` in draft-04) maps to, with the same mapping
and checks datamodel-code-generator applies (`get_ref_body_from_local_http_path`):

    python http_ref_mirror.py <dir> <resource>...

A resource whose root id that mapping rejects (no id, not http(s), or a path that would leave
<dir>) is skipped with a note: datamodel-code-generator could not read it from the mirror
either, so a `$ref` to it fails that tool's cell alone.

Exit codes: 0 written, 2 usage or I/O error, or two resources mapping to one file.
"""

import json
import shutil
import sys
from pathlib import Path
from urllib.parse import unquote, urldefrag, urlparse


def fail(message: str) -> None:
    sys.stderr.write(f"http_ref_mirror: {message}\n")
    sys.exit(2)


def mirror_path(root: Path, resource: str) -> Path | None:
    """The file `resource` is mirrored to, or None when its root id cannot be mapped."""
    with open(resource, encoding="utf-8") as file:
        document = json.load(file)
    uri = document.get("$id", document.get("id")) if isinstance(document, dict) else None
    if not isinstance(uri, str):
        return None
    parsed = urlparse(urldefrag(uri).url)
    host = parsed.netloc.rpartition("@")[2]
    parts = [unquote(part) for part in parsed.path.split("/") if part]
    if parsed.scheme not in {"http", "https"} or not host or not parts:
        return None
    if any(part in {".", ".."} or "/" in part or "\\" in part for part in parts):
        return None
    base = root.resolve()
    target = (base / Path(host, *parts)).resolve()
    if not target.is_relative_to(base):
        return None
    return target


def main() -> None:
    if len(sys.argv) < 3:
        fail("usage: http_ref_mirror <dir> <resource>...")
    root = Path(sys.argv[1])
    written: dict[Path, str] = {}
    for resource in sys.argv[2:]:
        try:
            target = mirror_path(root, resource)
            if target is None:
                sys.stderr.write(
                    f"http_ref_mirror: skipping {resource}: its root id is not an http(s) URL"
                    " datamodel-code-generator can map\n"
                )
                continue
            if target in written:
                fail(f"{resource} and {written[target]} map to the same file {target}")
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(resource, target)
        except (OSError, json.JSONDecodeError) as error:
            fail(f"{resource}: {error}")
        written[target] = resource


if __name__ == "__main__":
    main()
