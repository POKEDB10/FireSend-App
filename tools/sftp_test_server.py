import argparse
import asyncio
import hashlib
import os
from pathlib import Path
import re
import shlex
import shutil
import stat as stat_mod
import time

import asyncssh

# os.path.isjunction came with Python 3.12; only Windows has junctions.
IS_JUNCTION = getattr(os.path, "isjunction", lambda path: False)


def safe_print(*args, **kwargs):
    try:
        print(*args, **kwargs)
    except OSError:
        pass


class ServerState:
    def __init__(
        self,
        rotate_key_after: int = 0,
        drop_after_bytes: int = 0,
        drop_times: int = 1,
        fail_read_unsupported_after_bytes: int = 0,
        fail_write_unsupported_after_bytes: int = 0,
        fail_relay_exec_once: bool = False,
        relay_dest_root: str = "",
        relay_exec: str = "ok",
        latency_ms: float = 0.0,
        hash_mode: str = "real",
        hash_fail_times: int = 0,
        fail_read_unsupported_times: int = 1,
        fail_rename_into_place: bool = False,
        kbdint_only: bool = False,
        max_read_size: int = 0,
        stall_after_bytes: int = 0,
        stall_secs: float = 30.0,
        stall_times: int = 1,
        hash_delay_secs: float = 0.0,
        stall_on: str = "",
        no_auth: bool = False,
        log_io: bool = False,
    ):
        self.no_auth = no_auth
        self.log_io = log_io
        self.channels_per_connection = 0
        self.more_channels = "wait"
        self.max_connections = 0
        self.open_connections: set[object] = set()
        self.io_names: dict[int, str] = {}
        self.stall_after_bytes = stall_after_bytes
        self.stall_on = stall_on
        self.stall_secs = stall_secs
        self.stall_times = stall_times
        self.stalls_done = 0
        self.hash_delay_secs = hash_delay_secs
        self.fail_rename_into_place = fail_rename_into_place
        self.kbdint_only = kbdint_only
        self.fail_read_unsupported_times = fail_read_unsupported_times
        self.hash_mode = hash_mode
        self.hash_fail_times = hash_fail_times
        self.hash_calls = 0
        self.rotate_key_after = rotate_key_after
        self.drop_after_bytes = drop_after_bytes
        self.drop_times = drop_times
        self.fail_read_unsupported_after_bytes = fail_read_unsupported_after_bytes
        self.fail_write_unsupported_after_bytes = fail_write_unsupported_after_bytes
        self.fail_relay_exec_once = fail_relay_exec_once
        self.relay_dest_root = relay_dest_root
        self.relay_exec = relay_exec
        self.latency_ms = latency_ms
        self.max_read_size = max_read_size
        self.relay_exec_failed = 0
        self.connection_count = 0
        self.drops_performed = 0
        self.total_bytes_sent = 0
        self.total_sftp_read_bytes = 0
        self.unsupported_injected = 0
        self.total_sftp_write_bytes = 0
        self.write_unsupported_injected = 0
        self.auth_begun_count = 0
        self.password_auth_count = 0
        self.rotated_options: asyncssh.SSHServerConnectionOptions | None = None


class ConfigurableServer(asyncssh.SSHServer):
    def __init__(
        self,
        username: str,
        password: str,
        state: ServerState,
    ):
        self.username = username
        self.password = password
        self.state = state

    def connection_made(self, conn: asyncssh.SSHServerConnection) -> None:
        self.state.connection_count += 1
        current_conn = self.state.connection_count
        self.state.open_connections.add(self)
        if self.state.max_connections and len(self.state.open_connections) > self.state.max_connections:
            conn.abort()
            return

        # Rotate host key if threshold reached
        if (
            self.state.rotate_key_after > 0
            and current_conn > self.state.rotate_key_after
            and self.state.rotated_options is not None
        ):
            conn._server_host_keys = self.state.rotated_options.server_host_keys
            conn._all_server_host_keys = self.state.rotated_options.all_server_host_keys
            conn._server_host_key_algs = list(self.state.rotated_options.server_host_keys.keys())

        # Drop socket after transmitting threshold bytes
        if self.state.drop_after_bytes > 0:
            bytes_sent_on_conn = 0
            orig_write = conn._transport.write
            server_state = self.state

            def drop_aware_write(data: bytes) -> None:
                nonlocal bytes_sent_on_conn
                bytes_sent_on_conn += len(data)
                server_state.total_bytes_sent += len(data)
                if (
                    bytes_sent_on_conn >= server_state.drop_after_bytes
                    and server_state.drops_performed < server_state.drop_times
                ):
                    server_state.drops_performed += 1
                    safe_print(
                        f"FAULT INJECTION: Dropping socket after {bytes_sent_on_conn} bytes "
                        f"(drop #{server_state.drops_performed}/{server_state.drop_times})",
                        flush=True,
                    )
                    conn.abort()
                    return
                return orig_write(data)

            conn._transport.write = drop_aware_write

        # --channels-per-connection: like game host panels (Pterodactyl), which serve a few channels only.
        if self.state.channels_per_connection:
            room = asyncio.Semaphore(self.state.channels_per_connection)
            used = waiting = 0
            open_session = conn._process_session_open

            def limited_session_open(packet):  # noqa: ANN001, ANN202
                nonlocal used, waiting
                if self.state.more_channels == "refuse":
                    if used >= self.state.channels_per_connection:
                        raise asyncssh.ChannelOpenError(4, "too many open channels")
                    chan, session = open_session(packet)
                    used += 1

                    def closed(_) -> None:  # noqa: ANN001
                        nonlocal used
                        used -= 1

                    asyncio.ensure_future(chan.wait_closed()).add_done_callback(closed)
                    return chan, session
                chan, session = open_session(packet)

                waiting += 1
                if self.state.more_channels == "jam" and waiting > 17:
                    conn._transport.pause_reading()

                async def when_there_is_room():  # noqa: ANN202
                    nonlocal waiting
                    await room.acquire()
                    waiting -= 1
                    asyncio.ensure_future(chan.wait_closed()).add_done_callback(lambda _: room.release())
                    return session

                return chan, when_there_is_room()

            conn._process_session_open = limited_session_open

    def connection_lost(self, exc: Exception | None) -> None:
        self.state.open_connections.discard(self)

    def connection_requested(self, dest_host: str, dest_port: int, orig_host: str, orig_port: int) -> bool:
        # ProxyJump tests tunnel through this server to itself; loopback only.
        return dest_host in ("127.0.0.1", "localhost", "::1")

    def begin_auth(self, username: str) -> bool:
        self.state.auth_begun_count += 1
        safe_print(f"AUTH_EVENT: begin_auth for {username} (conn #{self.state.connection_count})", flush=True)
        # --no-auth: no authentication required (the client's "none" request succeeds).
        return not self.state.no_auth

    def password_auth_supported(self) -> bool:
        return not self.state.kbdint_only

    def kbdint_auth_supported(self) -> bool:
        return self.state.kbdint_only

    def get_kbdint_challenge(self, username: str, lang: str, submethods: str):
        # FreeBSD's wording: the name of the user in the question must not make a client answer with the name.
        return "", "", "", [(f"Password for {username}@server: ", False)]

    def validate_kbdint_response(self, username: str, responses) -> bool:
        safe_print(f"AUTH_EVENT: keyboard-interactive for {username}", flush=True)
        return username == self.username and list(responses) == [self.password]

    def validate_password(self, username: str, password: str) -> bool:
        self.state.password_auth_count += 1
        safe_print(f"AUTH_EVENT: validate_password for {username} (conn #{self.state.connection_count})", flush=True)
        return username == self.username and password == self.password


# A file whose name ends with one of these is served as that special type (Windows has no mkfifo). Opening one fails
# loudly: a client must never open a socket, FIFO or device.
FAKE_SPECIAL_TYPES = {
    b".fake-fifo": stat_mod.S_IFIFO,
    b".fake-sock": stat_mod.S_IFSOCK,
    b".fake-chr": stat_mod.S_IFCHR,
    b".fake-blk": stat_mod.S_IFBLK,
    b".fake-link": stat_mod.S_IFLNK,
}


# A file whose name ends with this is a link to the folder it lies in: a walk that follows it never ends.
FAKE_LOOP = b".fake-loop"
# ... and with this, a link to nothing.
FAKE_DEAD = b".fake-dead"


def _fake_special_type(path):
    if path.endswith((FAKE_LOOP, FAKE_DEAD)):
        return stat_mod.S_IFLNK
    return next((kind for suffix, kind in FAKE_SPECIAL_TYPES.items() if path.endswith(suffix)), None)


class CustomSFTPServer(asyncssh.SFTPServer):
    def __init__(self, chan: asyncssh.SSHServerChannel, state: ServerState, chroot: bytes | None = None):
        super().__init__(chan, chroot=chroot)
        self.state = state
        self.read_unsupported_injected_here = False

    login_dir = b""  # --login-dir

    def realpath(self, path):
        self._refuse("fail_realpath_matching", path, asyncssh.sftp.SFTPFailure)
        return self.login_dir if self.login_dir and path == b"." else super().realpath(path)

    def map_path(self, path):
        # What a loop link leads to: a/x.fake-loop/b is a/b.
        parts = [part for part in path.split(b"/") if not part.endswith(FAKE_LOOP)]
        return super().map_path(b"/".join(parts) or b"/")

    def read(self, file_obj, offset, size):
        # A session that once answered "unsupported" keeps doing so: reads already in flight get no data either.
        if self.read_unsupported_injected_here:
            raise asyncssh.sftp.SFTPOpUnsupported("Simulated SFTP read unsupported on pipelining")
        if (
            self.state.fail_read_unsupported_after_bytes > 0
            and self.state.unsupported_injected < self.state.fail_read_unsupported_times
            and self.state.total_sftp_read_bytes >= self.state.fail_read_unsupported_after_bytes
        ):
            self.read_unsupported_injected_here = True
            self.state.unsupported_injected += 1
            safe_print(
                f"FAULT INJECTION: Raising SFTPOpUnsupported on read after {self.state.total_sftp_read_bytes} bytes",
                flush=True,
            )
            raise asyncssh.sftp.SFTPOpUnsupported("Simulated SFTP read unsupported on pipelining")
        eof = getattr(self.state, "eof_after_bytes", None)
        if eof is not None:
            if offset >= eof:
                return b""
            size = min(size, eof - offset)
        if self.state.max_read_size > 0 and size > self.state.max_read_size:
            size = self.state.max_read_size
        self._log_io_start("read", file_obj, offset)
        data = super().read(file_obj, offset, size)
        self.state.total_sftp_read_bytes += len(data)
        return data

    def fstat(self, file_obj):
        return self._without_size(super().fstat(file_obj))

    def _without_size(self, result):
        # --no-stat-size, --no-times: a server that does not say how big or how old a file is.
        no_size, no_times = (getattr(self.state, name, False) for name in ("no_stat_size", "no_times"))
        if not no_size and not no_times:
            return result
        attrs = result if isinstance(result, asyncssh.SFTPAttrs) else asyncssh.SFTPAttrs.from_local(result)
        if no_size:
            attrs.size = None
        if no_times:
            attrs.atime = attrs.mtime = None
        return attrs

    async def _write_later(self, file_obj, offset, data):
        await asyncio.sleep(self.state.stall_secs)
        return super().write(file_obj, offset, data)

    def write(self, file_obj, offset, data):
        if offset == getattr(self.state, "slow_write_at", -1):
            return self._write_later(file_obj, offset, data)
        if (
            self.state.fail_write_unsupported_after_bytes > 0
            and self.state.write_unsupported_injected == 0
            and self.state.total_sftp_write_bytes >= self.state.fail_write_unsupported_after_bytes
        ):
            self.state.write_unsupported_injected += 1
            safe_print(
                f"FAULT INJECTION: Raising SFTPOpUnsupported on write after {self.state.total_sftp_write_bytes} bytes",
                flush=True,
            )
            raise asyncssh.sftp.SFTPOpUnsupported("Simulated SFTP write unsupported on upload")
        disk = getattr(self.state, "disk_bytes", 0)
        if disk and self.state.total_sftp_write_bytes + len(data) > disk:
            raise asyncssh.sftp.SFTPFailure("Failure")  # what OpenSSH answers for ENOSPC
        self._log_io_start("write", file_obj, offset)
        result = super().write(file_obj, offset, data)
        self.state.total_sftp_write_bytes += result
        return result

    def statvfs(self, path):
        disk = getattr(self.state, "disk_bytes", 0)
        if not disk:
            return super().statvfs(path)
        free = max(0, disk - self.state.total_sftp_write_bytes)
        return asyncssh.sftp.SFTPVFSAttrs(bsize=4096, frsize=1, blocks=disk, bfree=free, bavail=free)

    def _another_file_first(self, newpath):
        # --file-before-rename: somebody else's file takes the new name right before the rename.
        needle = getattr(self.state, "file_before_rename", b"")
        if needle and os.path.basename(newpath) == needle:
            self.state.file_before_rename = b""
            with open(asyncssh.sftp._to_local_path(self.map_path(newpath)), "xb") as theirs:
                theirs.write(b"theirs")

    def _refuse_rename_into_place(self, oldpath):
        # Refuse renaming an upload temp onto its final name; moving the old file aside still works.
        name = os.path.basename(oldpath)
        if self.state.fail_rename_into_place and b".firesend-" in name and b".firesend-old" not in name:
            safe_print(f"FAULT INJECTION: Refusing rename of {oldpath!r}", flush=True)
            raise asyncssh.sftp.SFTPFailure("Simulated rename failure")
        needle = getattr(self.state, "fail_rename_matching", b"")
        if needle and needle in name:
            safe_print(f"FAULT INJECTION: Refusing rename of {oldpath!r}", flush=True)
            raise asyncssh.sftp.SFTPFailure("Simulated rename failure")

    def _log_io_start(self, kind, file_obj, offset):
        # --log-io: the offset of the first read or write on each opened file (a resume starts above 0).
        name = self.state.io_names.pop(id(file_obj), None)
        if name is not None:
            safe_print(f"IO_START {kind} {name} {offset}", flush=True)

    def _with_fake_type(self, path, result, link=False):
        kind = _fake_special_type(path)
        if kind is None and link:
            kind = stat_mod.S_IFLNK
        if kind is None:
            return result
        attrs = asyncssh.SFTPAttrs.from_local(result)
        attrs.permissions = kind | stat_mod.S_IMODE(attrs.permissions)
        return attrs

    def _refuse(self, option, path, error=asyncssh.sftp.SFTPPermissionDenied):
        needle = getattr(self.state, option, b"")
        if needle and needle in path:
            safe_print(f"FAULT INJECTION: {option} {path!r}", flush=True)
            raise error(f"Simulated refusal ({option})")

    def remove(self, path):
        self._refuse("fail_remove_matching", path)
        if getattr(self.state, "fail_remove_times", 0) > 0:
            self.state.fail_remove_times -= 1
            raise asyncssh.sftp.SFTPPermissionDenied("Simulated refusal: the file is open")
        return super().remove(path)

    def mkdir(self, path, attrs):
        self._refuse("fail_mkdir_matching", path)
        return super().mkdir(path, attrs)

    def fsetstat(self, file_obj, attrs):
        if getattr(self.state, "no_modes", False) and attrs.permissions is not None:
            raise asyncssh.sftp.SFTPPermissionDenied("Simulated FSETSTAT refusal")
        return super().fsetstat(file_obj, attrs)

    def lstat(self, path):
        self._refuse("fail_lstat_matching", path)
        # Python calls a junction (Windows) a folder; to a server it is a link.
        return self._without_size(self._with_fake_type(path, super().lstat(path), IS_JUNCTION(asyncssh.sftp._to_local_path(self.map_path(path)))))

    async def scandir(self, path):
        # READDIR attributes show the fake type too (asyncssh's own scandir reads os.scandir).
        needle = getattr(self.state, "fail_list_matching", b"")
        async for name in super().scandir(path):
            if needle and needle in os.path.basename(path):
                raise asyncssh.sftp.SFTPPermissionDenied("Simulated READDIR failure")
            kind = _fake_special_type(name.filename)
            if kind is not None and name.attrs.permissions is not None:
                name.attrs.permissions = kind | stat_mod.S_IMODE(name.attrs.permissions)
            if getattr(self.state, "no_list_size", False):
                name.attrs.size = None
            yield name

    def stat(self, path):
        if path.endswith(FAKE_DEAD):
            raise asyncssh.sftp.SFTPNoSuchFile("Simulated link to nothing")
        result = super().stat(path)
        return self._without_size(result if path.endswith(FAKE_LOOP) else self._with_fake_type(path, result))

    def open(self, path, pflags, attrs):
        if _fake_special_type(path) is not None:
            safe_print(f"FAULT INJECTION: Refusing OPEN of special file {path!r}", flush=True)
            raise asyncssh.sftp.SFTPFailure("Simulated special file: never open it")
        needle = getattr(self.state, "fail_open_matching", b"")
        if needle and needle in os.path.basename(path):
            raise asyncssh.sftp.SFTPPermissionDenied("Simulated OPEN failure")
        if getattr(self.state, "open_truncates", False) and pflags & 0x02:  # FXF_WRITE
            pflags |= 0x10  # FXF_TRUNC
        file_obj = super().open(path, pflags, attrs)
        if self.state.log_io:
            self.state.io_names[id(file_obj)] = os.path.basename(path).decode("utf-8", "replace")
        needle = getattr(self.state, "fail_close_matching", b"")
        if needle and needle in os.path.basename(path):
            self.state.fail_close_handles.add(id(file_obj))
        return file_obj

    def close(self, file_obj):
        super().close(file_obj)
        if id(file_obj) in getattr(self.state, "fail_close_handles", set()):
            self.state.fail_close_handles.discard(id(file_obj))
            safe_print("FAULT INJECTION: Refusing CLOSE", flush=True)
            raise asyncssh.sftp.SFTPFailure("Simulated close failure")

    def rename(self, oldpath, newpath):
        self._another_file_first(newpath)
        self._refuse_rename_into_place(oldpath)
        if getattr(self.state, "v3_rename", False) and os.path.lexists(asyncssh.sftp._to_local_path(self.map_path(newpath))):
            raise asyncssh.sftp.SFTPFailure("Simulated SFTP v3 rename: the new name exists")
        if getattr(self.state, "rename_replaces", False):
            os.replace(*(asyncssh.sftp._to_local_path(self.map_path(p)) for p in (oldpath, newpath)))
            return None
        return super().rename(oldpath, newpath)

    def posix_rename(self, oldpath, newpath):
        if getattr(self.state, "v3_rename", False):
            raise asyncssh.sftp.SFTPOpUnsupported("Simulated SFTP v3 server: no posix-rename")
        self._another_file_first(newpath)
        self._refuse_rename_into_place(oldpath)
        return super().posix_rename(oldpath, newpath)

    def setstat(self, path, attrs):
        if getattr(self.state, "no_modes", False) and attrs.permissions is not None:
            raise asyncssh.sftp.SFTPPermissionDenied("Simulated SETSTAT refusal")
        needle = getattr(self.state, "fail_setstat_matching", b"")
        if needle and needle in os.path.basename(path):
            raise asyncssh.sftp.SFTPFailure("Simulated SETSTAT failure")
        if getattr(self.state, "reject_setstat_size", False) and attrs.size is not None:
            raise asyncssh.sftp.SFTPFailure("Unexpected size in SETSTAT")
        local_path = asyncssh.sftp._to_local_path(self.map_path(path))
        if attrs.size is not None:
            try:
                os.truncate(local_path, attrs.size)
            except OSError:
                pass
        atime_ns = asyncssh.sftp._tuple_to_nsec(attrs.atime, attrs.atime_ns) if attrs.atime is not None else None
        mtime_ns = asyncssh.sftp._tuple_to_nsec(attrs.mtime, attrs.mtime_ns) if attrs.mtime is not None else None
        if (atime_ns is None and mtime_ns is not None) or (atime_ns is not None and mtime_ns is None):
            try:
                st = os.stat(local_path)
                if atime_ns is None:
                    atime_ns = st.st_atime_ns
                if mtime_ns is None:
                    mtime_ns = st.st_mtime_ns
            except OSError:
                pass
        if atime_ns is not None and mtime_ns is not None:
            try:
                os.utime(local_path, ns=(atime_ns, mtime_ns))
            except OSError:
                pass
        if attrs.permissions is not None:
            try:
                import stat as stat_mod
                os.chmod(local_path, stat_mod.S_IMODE(attrs.permissions))
            except OSError:
                pass
        return None


def _moved_aside(target: bytes) -> bool:
    """Whether a file moved aside for `target` is there (<target>.firesend-old-<id>)."""
    folder, name = os.path.split(os.fsencode(target))
    try:
        return any(other.startswith(name + b".firesend-old") for other in os.listdir(folder))
    except OSError:
        return False


def _rename_target(packet) -> bytes:
    """The new name of an SSH_FXP_RENAME packet, without consuming it."""
    idx = packet._idx
    try:
        packet.get_string()
        return packet.get_string()
    except Exception:
        return b""
    finally:
        packet._idx = idx


def _extended_name(packet) -> bytes:
    """The extension name of an SSH_FXP_EXTENDED packet, without consuming it."""
    idx = packet._idx
    try:
        return packet.get_string()
    except Exception:
        return b""
    finally:
        packet._idx = idx


class CustomSFTPServerHandler(asyncssh.sftp.SFTPServerHandler):
    async def recv_packets(self) -> None:
        """Receive and process SFTP packets with concurrent in-flight latency modeling."""
        pending_tasks = set()
        try:
            while self._reader:
                packet = await self.recv_packet()
                pkttype = packet.get_byte()
                pktid = packet.get_uint32()
                self.log_received_packet(pkttype, pktid, packet)

                # Stall: stop serving reads/writes for --stall-secs once every --stall-after-bytes moved.
                # --stall-on: stall on the first OPEN, READ or WRITE packet instead (before any byte moved), or on the
                # first CLOSE or RENAME (SSH_FXP_RENAME or posix-rename@openssh.com) after the data is in.
                state = getattr(self._server, "state", None)
                stall_on = getattr(state, "stall_on", "")
                stall_on_type = {"open": 3, "read": 5, "write": 6, "close": 4, "rename": 18}.get(stall_on)
                if stall_on == "rename" and pkttype == 200 and _extended_name(packet) == b"posix-rename@openssh.com":
                    stall_on_type = 200
                if stall_on in ("close", "rename") and state.total_sftp_write_bytes == 0:
                    stall_on_type = None  # only once upload data is in (a listing's CLOSE does not count)
                if (
                    getattr(state, "deaf_on_close_after_read", False)
                    and pkttype == 4
                    and state.total_sftp_read_bytes > 0
                    and state.stalls_done < state.stall_times
                ):
                    # The whole server stops answering (no CLOSE reply, no CHANNEL_CLOSE): the event loop is blocked.
                    state.stalls_done += 1
                    safe_print(f"FAULT INJECTION: deaf for {state.stall_secs}s on CLOSE after a download", flush=True)
                    time.sleep(state.stall_secs)
                if (
                    getattr(state, "stall_rename_after_aside", False)
                    and pkttype == 18
                    and state.stalls_done < state.stall_times
                    and _moved_aside(asyncssh.sftp._to_local_path(self._server.map_path(_rename_target(packet))))
                ):
                    stall_on_type = 18
                if (
                    state is not None
                    and (state.stall_after_bytes > 0 or stall_on_type is not None)
                    and pkttype in (5, 6, stall_on_type)  # SSH_FXP_READ, SSH_FXP_WRITE
                    and state.stalls_done < state.stall_times
                ):
                    moved = state.total_sftp_read_bytes + state.total_sftp_write_bytes
                    if (pkttype == stall_on_type) if stall_on_type is not None else (
                        moved >= (state.stalls_done + 1) * state.stall_after_bytes
                    ):
                        state.stalls_done += 1
                        safe_print(
                            f"FAULT INJECTION: Stalling SFTP for {state.stall_secs}s after {moved} bytes "
                            f"(stall #{state.stalls_done}/{state.stall_times})",
                            flush=True,
                        )
                        # Like a real server, notice a client that gave up: then stop and close this
                        # session's files (on Windows an open handle would block the retry's rename).
                        deadline = asyncio.get_running_loop().time() + state.stall_secs
                        while asyncio.get_running_loop().time() < deadline:
                            await asyncio.sleep(0.05)
                            chan = self._writer.channel
                            if chan.is_closing() or chan.get_connection().is_closed():
                                safe_print("FAULT INJECTION: client closed during the stall", flush=True)
                                await self._cleanup(None)
                                return

                latency_ms = getattr(self._server.state, "latency_ms", 0) if hasattr(self._server, "state") else 0
                if latency_ms > 0:
                    async def process_delayed(ptype, pid, pkt):
                        try:
                            await asyncio.sleep(latency_ms / 1000.0)
                            await super(CustomSFTPServerHandler, self)._process_packet(ptype, pid, pkt)
                        except Exception:
                            pass

                    task = asyncio.create_task(process_delayed(pkttype, pktid, packet))
                    pending_tasks.add(task)
                    task.add_done_callback(pending_tasks.discard)
                else:
                    await self._process_packet(pkttype, pktid, packet)
        except asyncssh.packet.PacketDecodeError as exc:
            await self._cleanup(asyncssh.sftp.SFTPBadMessage(str(exc)))
        except EOFError:
            if pending_tasks:
                await asyncio.gather(*pending_tasks, return_exceptions=True)
            await self._cleanup(None)
        except (OSError, asyncssh.Error) as exc:
            if pending_tasks:
                await asyncio.gather(*pending_tasks, return_exceptions=True)
            await self._cleanup(exc)
        finally:
            if pending_tasks:
                await asyncio.gather(*pending_tasks, return_exceptions=True)


async def _custom_sftp_handler(sftp_server, reader, writer, sftp_version):
    import inspect
    if inspect.isawaitable(sftp_server):
        sftp_server = await sftp_server
    handler = CustomSFTPServerHandler(sftp_server, reader, writer, sftp_version)
    await handler.run()


asyncssh.sftp._sftp_handler = _custom_sftp_handler
asyncssh.sftp.run_sftp_server = lambda s, r, w, v: _custom_sftp_handler(s, r, w, v)
asyncssh.stream.run_sftp_server = lambda s, r, w, v: _custom_sftp_handler(s, r, w, v)


async def setup_server_instance(
    root: Path,
    host: str,
    port: int,
    username: str,
    password: str,
    host_key_file: str | None,
    state: ServerState,
    label: str | None = None,
    authorized_key: str | None = None,
):
    root.mkdir(parents=True, exist_ok=True)

    if host_key_file:
        key = asyncssh.read_private_key(host_key_file)
    else:
        key = asyncssh.generate_private_key("ssh-rsa")

    if state.rotate_key_after > 0:
        rotated_key = asyncssh.generate_private_key("ssh-rsa")
        state.rotated_options = await asyncssh.SSHServerConnectionOptions.construct(
            server_host_keys=[rotated_key]
        )

    async def handle_exec(process: asyncssh.SSHServerProcess) -> None:
        cmd = process.command or ""

        # --console: a game panel types the command into the console of the running game.
        if getattr(state, "console", False):
            with open(root.parent / f"{root.name}.console.log", "a", encoding="utf-8") as f:
                f.write(cmd + "\n")
            if state.console == "repeats":
                process.stdout.write(f"+ {cmd}\n".encode())
                await asyncio.sleep(0.15)
                process.stdout.write(cmd.replace("echo ", "").replace("$((40+2))", "42").encode() + b"\n")
                process.exit(0)
                return
            process.stdout.write(f"> {cmd}\nUnknown or incomplete command, see below for error\n".encode())
            while state.console == "busy" and not process.is_closing():
                process.stdout.write(b"[Server thread/INFO]: a player moved\n")
                await asyncio.sleep(0.2)
            process.exit(0)
            return

        if getattr(state, "fake_inotify", False) and "inotifywait" in cmd:
            process.stdout.write(b"MODIFY|/sub/f\n")
            await asyncio.sleep(1.5)
            process.exit(0)
            return

        # --fake-url-tool hang: a curl whose source went dead after 64 KiB (it never ends by itself).
        url_tool = getattr(state, "fake_url_tool", "")
        if url_tool:
            if cmd.startswith("command -v curl"):
                process.stdout.write(b"/usr/bin/curl\n")
                process.exit(0)
                return
            # A fetch comes as `sh -c '... exec curl ...'`, see ssh::ends_with_connection; older builds sent it bare.
            if cmd.startswith("sh -c ") and "exec curl " in cmd:
                cmd = "curl " + shlex.split(cmd)[2].split("exec curl ", 1)[1]
            if cmd.startswith("curl ") and url_tool == "real":
                # The PC's own curl, with the output file under the root.
                args = [arg for arg in shlex.split(cmd) if arg not in ("2>/dev/null", "</dev/null", "3<&-")]
                out = args.index("--output") + 1
                args[out] = str(root / args[out].lstrip("/"))
                proc = await asyncio.create_subprocess_exec(
                    *args, stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE
                )
                stdout, stderr = await proc.communicate()
                process.stdout.write(stdout)
                if "2>/dev/null" not in cmd:
                    process.stderr.write(stderr)
                safe_print(f"REAL CURL: {proc.returncode}", flush=True)
                process.exit(proc.returncode)
                return
            if cmd.startswith("curl "):
                m_out = re.search(r"--output\s+'([^']+)'", cmd)
                if m_out:
                    (root / m_out.group(1).lstrip("/\\")).write_bytes(b"u" * 65536)
                safe_print(f"FAKE CURL: hanging: {cmd}", flush=True)
                try:
                    await asyncio.sleep(600)
                except asyncio.CancelledError:
                    pass
                process.exit(28)
                return

        # The checksum of a big download comes as `sh -c '... exec sha256sum ...'`, see ssh::ends_with_connection.
        if cmd.startswith("sh -c ") and "exec sha256sum " in cmd:
            cmd = shlex.split(cmd)[2]

        # Handle remote SHA-256 verification queries
        if "sha256" in cmd or "shasum" in cmd or "openssl" in cmd:
            state.hash_calls += 1
            if state.hash_delay_secs > 0:
                await asyncio.sleep(state.hash_delay_secs)
            if state.hash_mode == "missing":
                process.stderr.write(b"No SHA-256 utility found (sha256sum/shasum/openssl).\n")
                process.exit(127)
                return
            if state.hash_calls <= state.hash_fail_times:
                process.stderr.write(b"sha256sum: read error: Input/output error\n")
                process.exit(1)
                return
            if state.hash_mode == "wrong":
                process.stdout.write(b"0" * 64 + b"  wrong\n")
                process.exit(0)
                return
            # `set -- <file> <file>...; if command -v sha256sum ...`: many files, the unreadable ones left out.
            if cmd.startswith("set -- "):
                for name in shlex.split(cmd[len("set -- "):cmd.index("; if command -v")]):
                    listed = root / name.lstrip("/")
                    if listed.is_file():
                        process.stdout.write(f"{hashlib.sha256(listed.read_bytes()).hexdigest()}  {name}\n".encode())
                    else:
                        process.stderr.write(f"sha256sum: {name}: No such file or directory\n".encode())
                process.exit(0)
                return
            m = re.search(r"--\s+['\"]?([^'\"|]+)['\"]?", cmd)
            filename = m.group(1).strip() if m else (cmd.strip().split()[-1] if cmd.strip().split() else "")
            filepath = root / filename.strip("'\"").lstrip("/\\")
            if filepath.is_file():
                data = filepath.read_bytes()
                # `head -c N -- <file> | sha256sum`: digest of the first N bytes only (upload resume prefix check).
                m_head = re.search(r"head\s+-c\s+(\d+)\s", cmd)
                if m_head:
                    data = data[: int(m_head.group(1))]
                h = hashlib.sha256(data).hexdigest()
                process.stdout.write(f"{h}  {filename}\n".encode())
                process.exit(0)
                return
            else:
                process.stderr.write(f"sha256sum: {filename}: No such file or directory\n".encode())
                process.exit(1)
                return

        # Handle rsync / scp direct relay simulation
        if "rsync" in cmd or "scp" in cmd:
            if state.fail_relay_exec_once and state.relay_exec_failed == 0:
                state.relay_exec_failed += 1
                safe_print("FAULT INJECTION: Aborting direct relay exec on first call", flush=True)
                process.abort()
                return
            log = root.parent / f"{root.name}.relay.log"

            def note(text: str) -> None:
                with open(log, "a", encoding="utf-8") as f:
                    f.write(text + "\n")

            note("run")
            if state.relay_exec == "refuse":  # e.g. no key for the other server
                process.exit(255)
                return
            if state.relay_exec == "hang":
                try:
                    await process.stdin.read()
                finally:
                    note("ended")
                process.exit(143)
                return
            names = re.search(r" -- '([^']+)' [^ ]+@[^ :]+:'([^']+)'", cmd)
            if state.relay_dest_root and names:
                data = (root / names.group(1).lstrip("/")).read_bytes()
                if state.relay_exec == "corrupt":
                    data = bytes(len(data))
                (Path(state.relay_dest_root) / names.group(2).lstrip("/")).write_bytes(data)
            process.stdout.write(b"mock direct relay completed\n")
            process.exit(0)
            return

        # Handle echo commands (remote exec verification)
        if "echo " in cmd:
            m = re.search(r"echo\s+['\"]?([^'\"|;&]+)['\"]?", cmd)
            val = m.group(1).strip() if m else "ok"
            process.stdout.write(f"{val}\n".encode())
            process.exit(0)
            return

        # Handle explicit exit status commands
        if "exit " in cmd:
            m_exit = re.search(r"exit\s+(\d+)", cmd)
            exit_code = int(m_exit.group(1)) if m_exit else 1
            process.stdout.write(f"exit {exit_code}\n".encode())
            process.exit(exit_code)
            return

        # Handle rm / rm -rf commands with strict root-containment check
        if cmd.startswith("rm ") or "rm -rf" in cmd or "rm -f" in cmd:
            root_resolved = root.resolve()
            parts = cmd.strip().split()
            paths = [p for p in parts[1:] if not p.startswith("-")]
            for p in paths:
                clean_p = p.strip("'\"").lstrip("/\\")
                target = (root / clean_p).resolve()
                try:
                    target.relative_to(root_resolved)
                except ValueError:
                    continue  # Refuse deleting outside root
                if target == root_resolved:
                    continue  # Refuse deleting root directory itself
                if target.is_dir():
                    shutil.rmtree(target, ignore_errors=True)
                elif target.is_file() or target.is_symlink():
                    try:
                        target.unlink()
                    except OSError:
                        pass
            process.exit(0)
            return

        parts = cmd.strip().split()
        filename = parts[-1] if parts else ""
        filepath = root / filename.strip("'\"").lstrip("/\\")
        try:
            with filepath.open("rb") as f:
                while True:
                    chunk = f.read(65536)  # 64 KiB
                    if not chunk:
                        break
                    process.stdout.write(chunk)
                    await asyncio.sleep(0)
            process.stdout.write_eof()
            process.exit(0)
        except FileNotFoundError:
            process.stderr.write(f"cat: {filename}: No such file or directory\n".encode())
            process.exit(1)
        except Exception as exc:  # noqa: BLE001
            process.stderr.write(str(exc).encode())
            process.exit(1)

    server = await asyncssh.listen(
        host,
        port,
        server_factory=lambda: ConfigurableServer(username, password, state),
        server_host_keys=[key],
        sftp_factory=lambda chan: CustomSFTPServer(chan, state, chroot=str(root).encode()),
        process_factory=handle_exec,
        encoding=None,
        # Public key auth only when --authorized-key names an authorized_keys file (then only those keys pass).
        **({"authorized_client_keys": authorized_key} if authorized_key else {}),
        # --channel-window: the receive window each channel offers (Dropbear's default is 24 KiB).
        **({"window": state.channel_window} if getattr(state, "channel_window", 0) else {}),
        # --kex: offer only these key exchanges (e.g. one libssh2 lacks, so only russh can connect).
        **({"kex_algs": state.kex_algs} if getattr(state, "kex_algs", None) else {}),
    )

    bound_port = server.sockets[0].getsockname()[1] if server.sockets else port
    if label:
        print(f"SFTP test server {label} listening on {host}:{bound_port} root={root}", flush=True)
    else:
        print(f"SFTP test server listening on {host}:{bound_port} root={root}", flush=True)

    return server, bound_port


async def run_server(args: argparse.Namespace):
    root_a = Path(args.root).resolve()
    state_a = ServerState(
        rotate_key_after=args.rotate_key_after,
        drop_after_bytes=args.drop_after_bytes,
        drop_times=args.drop_times,
        fail_read_unsupported_after_bytes=args.fail_read_unsupported_after_bytes,
        fail_write_unsupported_after_bytes=args.fail_write_unsupported_after_bytes,
        fail_relay_exec_once=args.fail_relay_exec_once,
        relay_dest_root=args.relay_dest_root,
        relay_exec=args.relay_exec,
        latency_ms=args.latency_ms,
        max_read_size=args.max_read_size,
        hash_mode=args.hash_mode,
        hash_fail_times=args.hash_fail_times,
        fail_read_unsupported_times=args.fail_read_unsupported_times,
        fail_rename_into_place=args.fail_rename_into_place,
        kbdint_only=args.kbdint_only,
        stall_after_bytes=args.stall_after_bytes,
        stall_secs=args.stall_secs,
        stall_times=args.stall_times,
        hash_delay_secs=args.hash_delay_secs,
        stall_on=args.stall_on,
        no_auth=args.no_auth,
        log_io=args.log_io,
    )
    state_a.eof_after_bytes = args.eof_after_bytes
    state_a.fail_setstat_matching = args.fail_setstat_matching.encode()
    state_a.fail_list_matching = args.fail_list_matching.encode()
    state_a.fail_remove_matching = args.fail_remove_matching.encode()
    state_a.fail_remove_times = args.fail_remove_times
    state_a.fail_lstat_matching = args.fail_lstat_matching.encode()
    state_a.fail_mkdir_matching = args.fail_mkdir_matching.encode()
    state_a.fail_realpath_matching = args.fail_realpath_matching.encode()
    state_a.no_modes = args.no_modes
    state_a.no_list_size = args.no_list_size
    state_a.fail_open_matching = args.fail_open_matching.encode()
    state_a.console = args.console
    state_a.reject_setstat_size = args.reject_setstat_size
    state_a.fail_close_matching = args.fail_close_matching.encode()
    state_a.fail_close_handles = set()
    state_a.fail_rename_matching = args.fail_rename_matching.encode()
    state_a.rename_replaces = args.rename_replaces
    state_a.open_truncates = args.open_truncates
    state_a.channels_per_connection = args.channels_per_connection
    state_a.more_channels = args.more_channels
    state_a.max_connections = args.max_connections
    state_a.v3_rename = args.v3_rename
    state_a.kex_algs = args.kex.split(",") if args.kex else None
    state_a.deaf_on_close_after_read = args.deaf_on_close_after_read
    state_a.stall_rename_after_aside = args.stall_rename_after_aside
    state_a.channel_window = args.channel_window
    state_a.fake_url_tool = args.fake_url_tool
    state_a.disk_bytes = args.disk_bytes
    state_a.no_stat_size = args.no_stat_size
    state_a.no_times = args.no_times
    state_a.file_before_rename = args.file_before_rename.encode()
    state_a.slow_write_at = args.slow_write_at
    state_a.fake_inotify = args.fake_inotify

    if args.dual:
        server_a, _ = await setup_server_instance(
            root=root_a,
            host=args.host,
            port=args.port,
            username=args.username,
            password=args.password,
            host_key_file=args.host_key_file,
            state=state_a,
            label="A",
            authorized_key=args.authorized_key,
        )

        root_b = Path(args.root_b).resolve() if args.root_b else (root_a.parent / f"{root_a.name}_b")
        state_b = ServerState()
        server_b, _ = await setup_server_instance(
            root=root_b,
            host=args.host_b or args.host,
            port=args.port_b,
            username=args.username_b or args.username,
            password=args.password_b or args.password,
            host_key_file=args.host_key_file_b,
            state=state_b,
            label="B",
        )
        await asyncio.gather(server_a.wait_closed(), server_b.wait_closed())
    else:
        server, _ = await setup_server_instance(
            root=root_a,
            host=args.host,
            port=args.port,
            username=args.username,
            password=args.password,
            host_key_file=args.host_key_file,
            state=state_a,
            authorized_key=args.authorized_key,
        )
        await server.wait_closed()


def main():
    parser = argparse.ArgumentParser(description="Run a local disposable SFTP test server.")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=2222, help="Port to listen on. 0 assigns ephemeral port.")
    parser.add_argument("--root", required=True)
    parser.add_argument("--username", default="user")
    parser.add_argument("--password", default="pass")
    parser.add_argument(
        "--host-key-file",
        default=None,
        help="Path to an existing PEM private key to use as the server host key.",
    )
    parser.add_argument(
        "--rotate-key-after",
        type=int,
        default=0,
        help="Rotate host key after N client handshakes.",
    )
    parser.add_argument(
        "--drop-after-bytes",
        type=int,
        default=0,
        help="Drop connection socket after transmitting N bytes.",
    )
    parser.add_argument(
        "--drop-times",
        type=int,
        default=1,
        help="Maximum number of connections to drop when --drop-after-bytes is active.",
    )
    parser.add_argument(
        "--fail-read-unsupported-after-bytes",
        type=int,
        default=0,
        help="Inject SSH_FX_OP_UNSUPPORTED on SFTP read after transmitting N bytes.",
    )
    parser.add_argument(
        "--fail-read-unsupported-times",
        type=int,
        default=1,
        help="How many SFTP sessions answer SSH_FX_OP_UNSUPPORTED to reads once --fail-read-unsupported-after-bytes is reached.",
    )
    parser.add_argument(
        "--fail-write-unsupported-after-bytes",
        type=int,
        default=0,
        help="Inject SSH_FX_OP_UNSUPPORTED on SFTP write after receiving N bytes.",
    )
    parser.add_argument(
        "--fail-relay-exec-once",
        action="store_true",
        default=False,
        help="Inject fault/abort on first rsync/scp relay exec request.",
    )
    parser.add_argument(
        "--relay-dest-root",
        default="",
        help="Root of the relay's destination server: rsync/scp execs copy into it. Without it they copy nothing and still end with 0.",
    )
    parser.add_argument(
        "--relay-exec",
        choices=["ok", "corrupt", "refuse", "hang"],
        default="ok",
        help="rsync/scp execs: copy, copy the wrong bytes, exit 255, or never end. Each one is noted in <root>.relay.log.",
    )
    parser.add_argument(
        "--latency-ms",
        type=float,
        default=0.0,
        help="Simulated per-packet round-trip latency in milliseconds.",
    )
    parser.add_argument(
        "--hash-mode",
        choices=["real", "missing", "wrong"],
        default="real",
        help="Remote SHA-256 exec: real digest, no hash tool (exit 127), or a wrong digest.",
    )
    parser.add_argument(
        "--hash-fail-times",
        type=int,
        default=0,
        help="Fail the first N remote SHA-256 exec calls with an I/O error (exit 1).",
    )
    parser.add_argument(
        "--fail-rename-into-place",
        action="store_true",
        default=False,
        help="Refuse every rename (plain or posix) whose source is an upload temp (.firesend-*).",
    )
    parser.add_argument("--eof-after-bytes", type=int, help="Return EOF at this offset without changing STAT.")
    parser.add_argument("--fail-setstat-matching", default="", help="Refuse SETSTAT on names containing this text.")
    parser.add_argument("--fail-list-matching", default="", help="Refuse READDIR on non-empty folders whose name contains this text.")
    parser.add_argument("--fail-open-matching", default="", help="Refuse OPEN on names containing this text.")
    parser.add_argument("--fail-remove-matching", default="", help="Refuse REMOVE on paths containing this text.")
    parser.add_argument("--fail-remove-times", type=int, default=0, help="Refuse the first N REMOVEs, like Windows while the file is open.")
    parser.add_argument("--fail-lstat-matching", default="", help="Refuse LSTAT on paths containing this text.")
    parser.add_argument("--fail-mkdir-matching", default="", help="Refuse MKDIR on paths containing this text.")
    parser.add_argument("--fail-realpath-matching", default="", help="Refuse REALPATH on paths containing this text.")
    parser.add_argument("--no-modes", action="store_true", help="Refuse SETSTAT and FSETSTAT with permissions.")
    parser.add_argument("--no-list-size", action="store_true", help="List folders without sizes.")
    parser.add_argument("--reject-setstat-size", action="store_true", help="Refuse SETSTAT carrying a file size.")
    parser.add_argument(
        "--fail-close-matching",
        default="",
        help="Answer SSH_FX_FAILURE to the CLOSE of every file opened with this text in its name (closed anyway).",
    )
    parser.add_argument(
        "--fail-rename-matching",
        default="",
        help="Refuse every rename (plain or posix) whose source name contains this text.",
    )
    parser.add_argument(
        "--v3-rename",
        action="store_true",
        help="SFTP v3 rename only: no posix-rename@openssh.com, and a plain rename onto an existing name is refused.",
    )
    parser.add_argument(
        "--stall-rename-after-aside",
        action="store_true",
        help="Stall (--stall-secs, --stall-times) on a RENAME onto a name whose <name>.firesend-old exists: the "
        "upload finalize after it moved the old file aside.",
    )
    parser.add_argument(
        "--kbdint-only",
        action="store_true",
        default=False,
        help="Offer keyboard-interactive auth (prompt answered with --password) instead of password auth.",
    )
    # Dual-server mode options
    parser.add_argument(
        "--dual",
        action="store_true",
        default=False,
        help="Run two SFTP servers concurrently for relay tests.",
    )
    parser.add_argument(
        "--max-read-size",
        type=int,
        default=0,
        help="Cap SFTP read reply payload at N bytes to test short reads.",
    )
    parser.add_argument(
        "--authorized-key",
        default=None,
        help="authorized_keys file (e.g. an ssh-keygen .pub): also accept public key auth, for these keys only.",
    )
    parser.add_argument(
        "--stall-after-bytes",
        type=int,
        default=0,
        help="Stop serving SFTP reads/writes for --stall-secs once N bytes moved (again at 2N, ... up to --stall-times).",
    )
    parser.add_argument(
        "--deaf-on-close-after-read",
        action="store_true",
        help="On the first CLOSE after file data was read, block the whole server for --stall-secs (--stall-times).",
    )
    parser.add_argument(
        "--kex",
        default=None,
        help="Comma-separated key exchange algorithms to offer (e.g. mlkem768x25519-sha256, which libssh2 lacks).",
    )
    parser.add_argument("--channels-per-connection", type=int, default=0, help="Serve only this many channels per connection (0: any).")
    parser.add_argument("--more-channels", choices=["wait", "refuse", "jam"], default="wait", help="What --channels-per-connection does to one more: no answer until one closed, refuse it, or like servers written in Go: no answer, and with more than 16 waiting nothing more is read from that connection.")
    parser.add_argument("--max-connections", type=int, default=0, help="Drop every connection above this many at once (0: any).")
    parser.add_argument("--console", nargs="?", const="ends", default="", choices=["ends", "busy", "repeats"], help="busy: goes on printing. repeats: a shell that shows each command first. Like a game panel: every command is typed into a game's console (<root>.console.log) and never runs.")
    parser.add_argument("--rename-replaces", action="store_true", help="RENAME replaces an existing file, as some servers do.")
    parser.add_argument("--open-truncates", action="store_true", help="Every OPEN for writing empties the file.")
    parser.add_argument("--file-before-rename", default="", help="Somebody else's file takes this name right before the first rename to it.")
    parser.add_argument("--no-times", action="store_true", help="Answer STAT without file times.")
    parser.add_argument("--no-stat-size", action="store_true", help="Answer STAT without a size.")
    parser.add_argument("--fake-inotify", action="store_true", help="inotifywait tells one change and ends after 1.5 s.")
    parser.add_argument("--slow-write-at", type=int, default=-1, help="Answer the write at this offset only after --stall-secs; the others at once.")
    parser.add_argument("--stall-secs", type=float, default=30.0, help="Length of each --stall-after-bytes stall.")
    parser.add_argument("--stall-times", type=int, default=1, help="How many --stall-after-bytes stalls to inject.")
    parser.add_argument(
        "--stall-on",
        choices=["open", "read", "write", "close", "rename"],
        default="",
        help="Stall (--stall-secs, --stall-times) on the first OPEN, READ or WRITE packet, before any byte moved, "
        "or on the first CLOSE or RENAME (plain or posix-rename@openssh.com).",
    )
    parser.add_argument(
        "--channel-window",
        type=int,
        default=0,
        help="Receive window each SSH channel offers, in bytes (0: asyncssh's 2 MiB; Dropbear uses 24576).",
    )
    parser.add_argument("--disk-bytes", type=int, default=0, help="A full disk: refuse writes after N bytes (0 = off).")
    parser.add_argument(
        "--fake-url-tool",
        choices=["hang", "real"],
        default="",
        help="Answer 'command -v curl' with a curl that writes 64 KiB to its --output file and then never ends "
        "(a remote URL fetch whose source went dead on the server). real: run the curl of this PC.",
    )
    parser.add_argument(
        "--hash-delay-secs",
        type=float,
        default=0.0,
        help="Wait this long before answering each remote SHA-256 exec.",
    )
    parser.add_argument(
        "--no-auth",
        action="store_true",
        default=False,
        help="Let every login in without credentials (SSH 'none' auth), so a test needs no stored secret.",
    )
    parser.add_argument(
        "--log-io",
        action="store_true",
        default=False,
        help="Print 'IO_START read|write <name> <offset>' for the first read or write on each opened file.",
    )
    parser.add_argument("--login-dir", default="", help="The folder a login starts in, e.g. /home/user (default: /).")
    parser.add_argument("--host-b", default="127.0.0.1")
    parser.add_argument("--port-b", type=int, default=0)
    parser.add_argument("--root-b", default=None)
    parser.add_argument("--username-b", default=None)
    parser.add_argument("--password-b", default=None)
    parser.add_argument("--host-key-file-b", default=None)

    args = parser.parse_args()
    CustomSFTPServer.login_dir = args.login_dir.encode()
    asyncio.run(run_server(args))


if __name__ == "__main__":
    main()

