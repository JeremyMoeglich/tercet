"""Reproduce the file icon bundle from the pinned Material Icon Theme distribution."""
from base64 import b64encode
from hashlib import sha512
from io import BytesIO
import json
from pathlib import Path
import tarfile
from urllib.request import urlopen

version = "5.40.0"
digest = "IrvgusbwtqxhUtVgUy0nToJcfN7CYVRdbBxKMfbo0vab9flVBHA5INZ9UiE5SgRj+PM6opCl5nn5TZdpm2UaxA=="
url = f"https://registry.npmjs.org/material-icon-theme/-/material-icon-theme-{version}.tgz"
data = urlopen(url, timeout=30).read()
if b64encode(sha512(data).digest()).decode() != digest:
    raise ValueError("Material Icon Theme archive checksum mismatch")

assets = Path(__file__).resolve().parents[1] / "assets"
with tarfile.open(fileobj=BytesIO(data)) as archive:
    manifest = json.load(archive.extractfile("package/dist/material-icons.json"))
    names = manifest["fileNames"]
    extensions = manifest["fileExtensions"]
    ids = {icon: i for i, icon in enumerate(sorted(set(names.values()) | set(extensions.values())))}
    svgs = []
    for icon in ids:
        path = Path(manifest["iconDefinitions"][icon]["iconPath"]).name
        svgs.append(archive.extractfile("package/icons/" + path).read().decode())
    bundle = {
        "names": {k.lower(): ids[v] for k, v in names.items()},
        "extensions": {k.lower(): ids[v] for k, v in extensions.items()},
        "svgs": svgs,
    }
    (assets / "material.json").write_text(json.dumps(bundle, indent=1, sort_keys=True) + "\n")
    (assets / "LICENSE-Material").write_bytes(archive.extractfile("package/LICENSE").read())
