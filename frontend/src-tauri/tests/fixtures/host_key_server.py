"""tools/sftp_test_server.py with chosen host keys, for the host-key pinning tests (F1a).

Same arguments as tools/sftp_test_server.py.
HOST_KEY_TYPES (env): comma-separated key types the server presents, e.g. "ecdsa-sha2-nistp256,ssh-ed25519".
HOST_KEY_DIR (env): folder with one private key per type (<type>.key), created on first use and reused, so a
restarted server keeps its keys, or drops a type by leaving it out of HOST_KEY_TYPES. Next to each key the fixture
writes <type>.sha256 and <type>.md5: the key's fingerprints as lower-case hex, as the client stores them.
HOST_KEY_ANNOUNCE=1 (env, round 36): after login the server announces all its keys (hostkeys-00@openssh.com) and
answers hostkeys-prove-00@openssh.com as HOST_KEY_PROVE says:
  openssh  (default) like OpenSSH 8.5+: an RSA key signs with rsa-sha2-512
  asyncssh asyncssh's own: an RSA key signs with ssh-rsa (SHA-1)
  bad-sig  every signature is over another session id
  refuse   REQUEST_FAILURE
  silent   never answers
Every prove request prints "hostkeys-prove <mode>: <key types>" on stdout.
"""

import hashlib
import importlib.util
import os
from pathlib import Path

import asyncssh
from asyncssh.packet import String

_SERVER = Path(__file__).resolve().parents[4] / "tools" / "sftp_test_server.py"
_spec = importlib.util.spec_from_file_location("sftp_test_server", _SERVER)
server = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(server)

KEY_DIR = Path(os.environ["HOST_KEY_DIR"])
TYPES = [t for t in os.environ["HOST_KEY_TYPES"].split(",") if t]
ANNOUNCE = os.environ.get("HOST_KEY_ANNOUNCE") == "1"
PROVE = os.environ.get("HOST_KEY_PROVE", "openssh")


def host_keys():
    KEY_DIR.mkdir(parents=True, exist_ok=True)
    keys = []
    for key_type in TYPES:
        path = KEY_DIR / f"{key_type}.key"
        if not path.exists():
            asyncssh.generate_private_key(key_type).write_private_key(str(path))
        key = asyncssh.read_private_key(str(path))
        blob = key.public_data
        (KEY_DIR / f"{key_type}.sha256").write_text(hashlib.sha256(blob).hexdigest())
        (KEY_DIR / f"{key_type}.md5").write_text(hashlib.md5(blob).hexdigest())
        keys.append(key)
    return keys


def prove(self, packet):
    """hostkeys-prove-00@openssh.com as HOST_KEY_PROVE says (asyncssh's own handler, plus the modes above)."""
    session_id = b"not-this-session" if PROVE == "bad-sig" else self._session_id
    prefix = String("hostkeys-prove-00@openssh.com") + String(session_id)
    names, signatures = [], []
    while packet:
        key_data = packet.get_string()
        key = self._all_server_host_keys.get(key_data)
        if key is None:
            names.append("not-ours")
            signatures = None
            break
        names.append(key.algorithm.decode())
        data = prefix + String(key_data)
        if key.algorithm == b"ssh-rsa" and PROVE != "asyncssh":
            signatures.append(String(key._key.sign(data, b"rsa-sha2-512")))
        else:
            signatures.append(String(key.sign(data)))
    print(f"hostkeys-prove {PROVE}: {','.join(names)}", flush=True)
    if PROVE == "silent":
        return
    if PROVE == "refuse" or signatures is None:
        self._report_global_response(False)
    else:
        self._report_global_response(b"".join(signatures))


asyncssh.connection.SSHServerConnection._process_hostkeys_prove_00_at_openssh_dot_com_global_request = prove

_listen = asyncssh.listen


async def listen(*args, **kwargs):
    kwargs["server_host_keys"] = host_keys()
    if ANNOUNCE:
        kwargs["send_server_host_keys"] = True
    return await _listen(*args, **kwargs)


asyncssh.listen = listen

if __name__ == "__main__":
    server.main()
