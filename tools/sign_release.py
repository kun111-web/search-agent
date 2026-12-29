"""Sign a verified release set with the publisher's Windows account. Never export the key."""
import argparse
from base64 import b64encode
import os
from pathlib import Path
import sys

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
import win32crypt

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests"))
import distribution

KEY = Path(os.environ["LOCALAPPDATA"]) / "Search Agent Publishing" / "ed25519-v1.dpapi"
CONTEXT = b"kun111-web/search-agent update v1\n"


def public(key):
    return b64encode(key.public_key().public_bytes_raw()).decode("ascii")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--initialize", action="store_true", help="Create a new publisher identity once")
    parser.add_argument("--files", type=Path)
    parser.add_argument("--windows-record", type=Path)
    args = parser.parse_args()
    if not __debug__ or ROOT in KEY.resolve().parents:
        raise SystemExit("Use normal Python with a separate local key directory")
    if args.initialize:
        KEY.parent.mkdir(exist_ok=True)
        key = Ed25519PrivateKey.generate()
        encrypted = win32crypt.CryptProtectData(key.private_bytes_raw(), "Search Agent publishing",
                                                None, None, None, 1)
        with KEY.open("xb") as stream:
            stream.write(encrypted)
        print(public(key))
        return
    if not args.files or not args.windows_record:
        parser.error("Pass --files and --windows-record from the verified tag build")
    distribution.verify(args.files, args.windows_record, distribution.version())
    key = Ed25519PrivateKey.from_private_bytes(win32crypt.CryptUnprotectData(KEY.read_bytes(), None, None, None, 1)[1])
    if public(key) != (ROOT / "desktop/update-key.txt").read_text(encoding="ascii").strip():
        raise SystemExit("The local signer does not match this build")
    manifest = (args.files / "SHA256SUMS.txt").read_bytes()
    signature = key.sign(CONTEXT + manifest)
    key.public_key().verify(signature, CONTEXT + manifest)
    print("<!-- search-agent-update-v1:" + b64encode(manifest).decode("ascii") +
          ":" + b64encode(signature).decode("ascii") + " -->")


if __name__ == "__main__":
    main()
