"""tools/sftp_test_server.py plus the SSH tar-stream exec commands, for the tar-stream folder transfer tests.

Same arguments as tools/sftp_test_server.py. Remote paths are under --root. Emulated, in Python (no shell, no
real tar on the server side):
- upload extract:  `... mkdir -p -- <stage>; "$TAR_BIN" -xof - -C <stage>; ...` reads the tar stream from stdin;
- upload finalize: the verify + move command (`VERIFY_MISMATCH` marker), see finalize() below;
- download stream: `... cd -- <parent>; "$TAR_BIN" -cf - -- <name>` writes a tar stream to stdout.
Every other command goes to the original server's exec handler.
- folder checksum: `cd -- <root> ...; find . -type f -exec sha256sum {} +` prints one line per file. A file named
  `damaged.bin` gets one byte changed while it is unpacked, its size stays. With a file named `elsewhere.bin` SFTP
  does not see what was unpacked, as on a server that shows its commands other folders.
A folder with a file named `slow-check.bin` takes 2 s for its checksums; one with `slow.bin` takes 16 s to finalize, and each finalize adds a line to <root>.finalized.
TAR_EXEC_AUTH_DELAY_SECS (env) makes every login wait that long before auth starts (slow handshakes).
"""

import asyncio
import hashlib
import importlib.util
import inspect
import io
import os
import re
import shlex
import shutil
import sys
import tarfile
from pathlib import Path

import asyncssh

_SERVER = Path(__file__).resolve().parents[4] / "tools" / "sftp_test_server.py"
_spec = importlib.util.spec_from_file_location("sftp_test_server", _SERVER)
server = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(server)

ROOT = Path(sys.argv[sys.argv.index("--root") + 1]).resolve()
AUTH_DELAY = float(os.environ.get("TAR_EXEC_AUTH_DELAY_SECS", "0"))


def local(remote: str) -> Path:
    path = (ROOT / remote.lstrip("/")).resolve()
    path.relative_to(ROOT)  # raises outside the root
    return path


def words(command: str) -> list:
    lexer = shlex.shlex(command, posix=True, punctuation_chars=True)
    lexer.whitespace_split = True
    return list(lexer)


def after(tokens: list, *marker: str) -> str:
    for i in range(len(tokens) - len(marker)):
        if tuple(tokens[i : i + len(marker)]) == marker:
            return tokens[i + len(marker)]
    raise ValueError(f"{marker} not in {tokens}")


def tree_stats(root: Path) -> str:
    files = dirs = size = 0
    for current, subdirs, names in os.walk(root):
        dirs += len(subdirs)
        for name in names:
            files += 1
            size += (Path(current) / name).stat().st_size
    return f"{files}:{dirs}:{size}"


def finalize(command: str) -> tuple:
    """The verify + move step (SRC=, DST=, STAGE= at its start): counts must match, then the extracted root
    becomes the target, or is merged into an existing target folder (same names replaced, the rest kept; with the
    `FIRESEND_KEPT` marker in the command same names are kept and counted)."""
    names = dict(t.split("=", 1) for t in words(command) if t.split("=", 1)[0] in ("SRC", "DST", "STAGE"))
    src, dst, stage = local(names["SRC"]), local(names["DST"]), local(names["STAGE"])
    try:
        expected = re.search(r'!= "(\d+:\d+:\d+)"', command).group(1)
        actual = tree_stats(src)
        if actual != expected:
            return 42, f"VERIFY_MISMATCH:{actual}\n"
        dst.parent.mkdir(parents=True, exist_ok=True)
        if not dst.exists():
            os.replace(src, dst)
            return 0, ""
        if not dst.is_dir():
            return 43, "FIRESEND_TARGET_NOT_FOLDER\n"
        kept = 0
        for current, subdirs, files in os.walk(src):
            rel = Path(current).relative_to(src)
            for name in subdirs:
                (dst / rel / name).mkdir(parents=True, exist_ok=True)
            for name in files:
                target = dst / rel / name
                if target.is_dir():
                    return 44, f"FIRESEND_TYPE_CONFLICT:./{(rel / name).as_posix()}\n"
                if target.exists() and "FIRESEND_KEPT" in command:
                    kept += 1
                    continue
                os.replace(Path(current) / name, target)
        return (45, f"FIRESEND_KEPT:{kept}\n") if kept else (0, "")
    finally:
        shutil.rmtree(stage, ignore_errors=True)


async def tar_exec(process) -> bool:
    command = process.command or ""
    if command.startswith("command -v tar "):  # the enqueue's probe (remote_tar_available)
        process.exit(0)
        return True
    if '"$TAR_BIN" -xof - -C' in command:
        stage = local(after(words(command), "-", "-C"))
        stage.mkdir(parents=True, exist_ok=True)
        try:
            data = await process.stdin.read()
        except Exception:  # noqa: BLE001 - the client closed the channel (cancel): extract nothing
            data = b""
        if data:
            with tarfile.open(fileobj=io.BytesIO(data)) as archive:
                # A real server would let its whole group write what Windows sent as 0666.
                if os.name == "nt" and "chmod -R go-w" not in command and any(m.mode & 0o022 for m in archive):
                    process.stderr.write(b"files open for writing\n")
                    process.exit(1)
                    return True
                extra = {"filter": "data"} if hasattr(tarfile, "data_filter") else {}
                archive.extractall(stage, **extra)
            for damaged in stage.rglob("damaged.bin"):
                damaged.write_bytes(b"\x00" + damaged.read_bytes()[1:])
            if any(stage.rglob("elsewhere.bin")):
                shutil.rmtree(stage)
        process.exit(0)
        return True
    if "find . -type f -exec sha256sum" in command:
        root = local(after(words(command), "cd", "--"))
        if any(root.rglob("slow-check.bin")):
            await asyncio.sleep(2)
        for path in sorted(p for p in root.rglob("*") if p.is_file()):
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            process.stdout.write(f"{digest}  ./{path.relative_to(root).as_posix()}\n".encode())
        process.exit(0)
        return True
    if "tar -chf - -- " in command:  # many small files at once (transfer/ahead.rs)
        with open(f"{ROOT}.bundles", "a", encoding="utf8") as log:
            log.write("run\n")
        mode = (Path(f"{ROOT}.bundle-mode").read_text() if Path(f"{ROOT}.bundle-mode").exists() else "ok").strip()
        if mode == "refuse":
            process.exit(127)
            return True
        folder = local(after(words(command), "cd", "--"))
        names = shlex.split(command.split(" && set -- ", 1)[1].split(" && { tar", 1)[0])
        buffer, digests = io.BytesIO(), []
        with tarfile.open(fileobj=buffer, mode="w", format=tarfile.GNU_FORMAT, dereference=True) as archive:
            for name in names:
                path = folder / name
                if not path.is_file():
                    continue
                info, data = archive.gettarinfo(str(path), arcname=name), path.read_bytes()
                info.name = name  # as GNU tar has it, with the ./
                if mode == "other-files":  # the shell sees another tree than SFTP
                    info.mtime -= 100
                if mode == "damaged":
                    data = b"\x00" + data[1:]
                archive.addfile(info, io.BytesIO(data))
                digests.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {name}\n")
        process.stdout.write(buffer.getvalue())
        if "sha256sum" in command:
            process.stderr.write("".join(digests).encode())
        process.exit(0)
        return True
    if '"$TAR_BIN" -cf -' in command:
        tokens = words(command)
        parent, name = local(after(tokens, "cd", "--")), words(command)[-1]
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode="w", format=tarfile.PAX_FORMAT) as archive:
            archive.add(parent / name, arcname=name)
        process.stdout.write(buffer.getvalue())
        process.exit(0)
        return True
    if "VERIFY_MISMATCH" in command:
        with open(f"{ROOT}.finalized", "a", encoding="utf8") as log:
            log.write("run\n")
        if any(ROOT.rglob("slow.bin")):
            await asyncio.sleep(16)
        code, stderr = finalize(command)
        if stderr:
            process.stderr.write(stderr.encode())
        process.exit(code)
        return True
    return False


_listen = asyncssh.listen


async def listen(*args, process_factory=None, server_factory=None, **kwargs):
    async def factory(process):
        if not await tar_exec(process):
            await process_factory(process)

    def slow_server():
        conn_server = server_factory()
        begin_auth = conn_server.begin_auth

        async def delayed(username):
            await asyncio.sleep(AUTH_DELAY)
            result = begin_auth(username)
            return await result if inspect.isawaitable(result) else result

        conn_server.begin_auth = delayed
        return conn_server

    factory_for_servers = slow_server if AUTH_DELAY > 0 else server_factory
    return await _listen(*args, process_factory=factory, server_factory=factory_for_servers, **kwargs)


asyncssh.listen = listen

if __name__ == "__main__":
    server.main()
