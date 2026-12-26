"""Install the signed macOS build without leaving a second launchable bundle."""

import ctypes
import os
from pathlib import Path
import shutil
import subprocess


TEAM = 'certificate leaf[subject.OU] = "TAMRUK8SL6"'
REQUIREMENT = f'identifier "com.inlucent.kernel" and {TEAM}'
# An installed copy can still have the earlier identifier.
INSTALLED = f'(identifier "com.inlucent.kernel" or identifier "com.danielkov.kernel") and {TEAM}'


def verify(app, requirement=REQUIREMENT):
    if app.is_symlink() or not app.is_dir():
        raise ValueError(f"Expected an app bundle at {app}")
    subprocess.run(["codesign", "--verify", "--deep", "--strict", f"-R={requirement}", app], check=True)


def install(build, destination):
    verify(build)
    if not os.path.lexists(destination):
        build.rename(destination)
        return

    verify(destination, INSTALLED)
    # macOS RENAME_SWAP keeps the installed path available throughout the update.
    # The previous app ends up at the disposable build path, not in Applications.
    libc = ctypes.CDLL(None, use_errno=True)
    rename_swap = 0x00000002
    if libc.renamex_np(os.fsencode(build), os.fsencode(destination), rename_swap):
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))
    shutil.rmtree(build)


if __name__ == "__main__":
    install(Path("target/native/Kernel.app"), Path("/Applications/Kernel.app"))
