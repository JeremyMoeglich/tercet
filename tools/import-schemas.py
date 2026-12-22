"""Reproduce the two offline schemas from SchemaStore (Apache-2.0)."""
from hashlib import sha256
from pathlib import Path
from urllib.request import urlopen

revision = "9953c64ebd074d60d5dd3305a9a41d18fb74dfb7"
base = f"https://raw.githubusercontent.com/SchemaStore/schemastore/{revision}/src/schemas/json"
assets = Path(__file__).resolve().parents[1] / "assets"
for name, digest in {
    "package": "71bc04c4b8ddbdaf9f35a46a3f8de2b3113919e76a5303529e79a8c0afa35451",
    "tsconfig": "dfcf832b2270f6485f913f1bedd57c1ddc510490b73982a13cc14c67989e2d6a",
}.items():
    data = urlopen(f"{base}/{name}.json", timeout=30).read()
    if sha256(data).hexdigest() != digest:
        raise ValueError(f"{name} schema checksum mismatch")
    (assets / f"{name}.schema.json").write_bytes(data)
