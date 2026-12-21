"""Install the signed macOS build without leaving a second launchable bundle."""

import ctypes
import os
from pathlib import Path
import shutil
import subprocess


REQUIREMENT = 'identifier "com.danielkov.kernel" and certificate leaf[subject.OU] = "TAMRUK8SL6"'


def verify(app):
    if app.is_symlink() or not app.is_dir():
        raise ValueError(f"Expected an app bundle at {app}")
    subprocess.run(["codesign", "--verify", "--deep", "--strict", f"-R={REQUIREMENT}", app], check=True)


def install(build, destination):
    verify(build)
    if not os.path.lexists(destination):
        build.rename(destination)
        return

    verify(destination)
    # macOS RENAME_SWAP keeps the installed path available throughout the update.
    # The previous app ends up at the disposable build path, not in Applications.
    libc = ctypes.CDLL(None, use_errno=True)
    rename_swap = 0x00000002
    if libc.renamex_np(os.fsencode(build), os.fsencode(destination), rename_swap):
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))
    shutil.rmtree(build)


if __name__ == "__main__":
    install(Path("src-tauri/target/release/bundle/macos/kernel.app"), Path("/Applications/Kernel.app"))
