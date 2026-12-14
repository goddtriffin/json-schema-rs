"""Lay a fixture's resource documents out the way datamodel-code-generator reads remote `$ref`s.

datamodel-code-generator takes no extra documents; its `--http-local-ref-path <dir>` instead
resolves each http(s) `$ref` from `<dir>/<host>/<path>` rather than fetching it. This copies
every resource to the place its root `$id` (`id` in draft-04) maps to, with the same mapping
datamodel-code-generator applies (`get_ref_body_from_local_http_path`):

    python http_ref_mirror.py <dir> <resource>...

Exit codes: 0 written, 2 usage, I/O error, or a resource without an absolute http(s) root id
(or two resources mapping to one file).
"""

import json
import shutil
import sys
from pathlib import Path
from urllib.parse import unquote, urldefrag, urlparse


def fail(message: str) -> None:
    sys.stderr.write(f"http_ref_mirror: {message}\n")
    sys.exit(2)


def mirror_path(root: Path, resource: str) -> Path:
    with open(resource, encoding="utf-8") as file:
        document = json.load(file)
    uri = document.get("$id", document.get("id")) if isinstance(document, dict) else None
    if not isinstance(uri, str):
        fail(f"{resource}: no root $id")
    parsed = urlparse(urldefrag(uri).url)
    host = parsed.netloc.rpartition("@")[2]
    parts = [unquote(part) for part in parsed.path.split("/") if part]
    if parsed.scheme not in {"http", "https"} or not host or not parts:
        fail(f"{resource}: root id {uri!r} is not an http(s) URL naming a document")
    if any(part in {".", ".."} or "\\" in part for part in parts):
        fail(f"{resource}: root id {uri!r} has a path datamodel-code-generator cannot map")
    return root.joinpath(host, *parts)


def main() -> None:
    if len(sys.argv) < 3:
        fail("usage: http_ref_mirror <dir> <resource>...")
    root = Path(sys.argv[1])
    written: dict[Path, str] = {}
    for resource in sys.argv[2:]:
        try:
            target = mirror_path(root, resource)
            if target in written:
                fail(f"{resource} and {written[target]} map to the same file {target}")
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(resource, target)
        except (OSError, json.JSONDecodeError) as error:
            fail(f"{resource}: {error}")
        written[target] = resource


if __name__ == "__main__":
    main()
