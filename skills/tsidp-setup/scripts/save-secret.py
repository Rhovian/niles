"""Save a tsidp UI client secret from an operator terminal on its Niles backend."""

import getpass
import os
from pathlib import Path
import re
import sys
from tempfile import NamedTemporaryFile
import warnings

from native import private_dir


def save_secret(client_id):
    if not re.fullmatch(r"[0-9a-f]{32}", client_id):
        raise ValueError("expected a tsidp client ID from the admin UI")
    directory = Path.home() / ".niles/tsidp-clients"
    private_dir(directory)
    path = directory / f"{client_id}.secret"
    ensure_secret_file(path)
    print(path)


def ensure_secret_file(path):
    if path.exists() or path.is_symlink():
        info = path.lstat()
        if path.is_symlink() or not path.is_file() or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise ValueError(f"{path} must be a private file owned by this user")
        if not re.fullmatch(rb"[0-9a-f]{64}\n?", path.read_bytes()):
            raise ValueError(f"invalid tsidp secret file: {path}")
        return
    # getpass can fall back to echoed input. Turn that fallback into an error.
    with open("/dev/tty", "w", encoding="utf-8") as terminal:
        with warnings.catch_warnings():
            warnings.simplefilter("error", getpass.GetPassWarning)
            secret = getpass.getpass("tsidp client secret: ", stream=terminal)
    if not re.fullmatch(r"[0-9a-f]{64}", secret):
        raise ValueError("expected a tsidp client secret from the admin UI")
    with NamedTemporaryFile(dir=path.parent, mode="w") as staged:
        staged.write(f"{secret}\n")
        staged.flush()
        os.link(staged.name, path)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: python3 save-secret.py <tsidp-client-id>")
    os.umask(0o077)
    try:
        save_secret(sys.argv[1])
    except (OSError, ValueError, EOFError, getpass.GetPassWarning) as error:
        sys.exit(str(error))
