use std::io::{self, Cursor};
use std::sync::atomic::{AtomicUsize, Ordering};
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use std::ffi::c_void;

pub const SSH2_AGENT_FAILURE: u8 = 5;
pub const SSH2_AGENT_SUCCESS: u8 = 6;
pub const SSH2_AGENTC_REQUEST_IDENTITIES: u8 = 11;
pub const SSH2_AGENT_IDENTITIES_ANSWER: u8 = 12;
pub const SSH2_AGENTC_SIGN_REQUEST: u8 = 13;
pub const SSH2_AGENT_SIGN_RESPONSE: u8 = 14;

pub const SSH_AGENT_RSA_SHA2_256: u32 = 2;
pub const SSH_AGENT_RSA_SHA2_512: u32 = 4;

static REQUEST_COUNTER: AtomicUsize = AtomicUsize::new(1);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentIdentity {
    pub pubkey_blob: Vec<u8>,
    pub comment: String,
}

pub enum AgentBackend {
    #[cfg(windows)]
    NamedPipe(tokio::net::windows::named_pipe::NamedPipeClient),
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
    #[cfg(windows)]
    Pageant,
    #[allow(dead_code)]
    None,
}

pub struct FireSendAgentClient {
    backend: AgentBackend,
}

#[cfg(windows)]
#[allow(non_camel_case_types, non_snake_case)]
#[allow(clippy::upper_case_acronyms)] // Win32 type names as the Windows API spells them
mod pageant_ffi {
    use std::ffi::c_void;

    pub type HWND = *mut c_void;
    pub type HANDLE = *mut c_void;
    pub type BOOL = i32;
    pub type DWORD = u32;
    pub type ULONG_PTR = usize;
    pub type LRESULT = isize;

    pub const WM_COPYDATA: u32 = 0x004A;
    pub const AGENT_COPYDATA_ID: usize = 0x804e50ba;
    pub const PAGE_READWRITE: DWORD = 0x04;
    pub const FILE_MAP_WRITE: DWORD = 0x02;
    pub const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;
    pub const AGENT_MAX_MSGLEN: usize = 8192;

    #[repr(C)]
    pub struct COPYDATASTRUCT {
        pub dwData: ULONG_PTR,
        pub cbData: DWORD,
        pub lpData: *mut c_void,
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn FindWindowA(lpClassName: *const u8, lpWindowName: *const u8) -> HWND;
        pub fn SendMessageA(hWnd: HWND, Msg: u32, wParam: usize, lParam: *const COPYDATASTRUCT) -> LRESULT;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateFileMappingA(
            hFile: HANDLE,
            lpFileMappingAttributes: *mut c_void,
            flProtect: DWORD,
            dwMaximumSizeHigh: DWORD,
            dwMaximumSizeLow: DWORD,
            lpName: *const u8,
        ) -> HANDLE;
        pub fn MapViewOfFile(
            hFileMappingObject: HANDLE,
            dwDesiredAccess: DWORD,
            dwFileOffsetHigh: DWORD,
            dwFileOffsetLow: DWORD,
            dwNumberOfBytesToMap: usize,
        ) -> *mut c_void;
        pub fn UnmapViewOfFile(lpBaseAddress: *const c_void) -> BOOL;
        pub fn CloseHandle(hObject: HANDLE) -> BOOL;
    }
}

impl FireSendAgentClient {
    /// Attempts connection to standard OpenSSH Agent named pipe or Pageant on Windows,
    /// or SSH_AUTH_SOCK on Unix.
    pub async fn connect() -> Result<Self, String> {
        #[cfg(windows)]
        {
            // 1. Try Windows OpenSSH agent named pipe
            if let Ok(client) = tokio::net::windows::named_pipe::ClientOptions::new().open(r"\\.\pipe\openssh-ssh-agent") {
                return Ok(Self {
                    backend: AgentBackend::NamedPipe(client),
                });
            }

            // 2. Check for running Pageant window
            if Self::is_pageant_available() {
                return Ok(Self {
                    backend: AgentBackend::Pageant,
                });
            }
        }

        // 3. Fallback to SSH_AUTH_SOCK environment variable
        if let Ok(sock) = std::env::var("SSH_AUTH_SOCK") {
            #[cfg(unix)]
            if let Ok(stream) = tokio::net::UnixStream::connect(&sock).await {
                return Ok(Self {
                    backend: AgentBackend::Unix(stream),
                });
            }

            #[cfg(windows)]
            if sock.starts_with(r"\\.\pipe\") {
                if let Ok(client) = tokio::net::windows::named_pipe::ClientOptions::new().open(&sock) {
                    return Ok(Self {
                        backend: AgentBackend::NamedPipe(client),
                    });
                }
            }
        }

        Err("No SSH agent available (neither \\\\.\\pipe\\openssh-ssh-agent nor Pageant detected)".to_string())
    }

    /// Checks whether Pageant window is detected on Windows.
    pub fn is_pageant_available() -> bool {
        #[cfg(windows)]
        {
            let hwnd = unsafe {
                pageant_ffi::FindWindowA(c"Pageant".as_ptr().cast(), c"Pageant".as_ptr().cast())
            };
            !hwnd.is_null()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Queries the agent for available SSH public keys / identities.
    pub async fn request_identities(&mut self) -> Result<Vec<AgentIdentity>, String> {
        let req = encode_request_identities();
        let resp = self.send_message(&req).await?;
        parse_identities_answer(&resp)
    }

    /// Requests the agent to sign a data challenge using the specified public key blob.
    pub async fn sign(&mut self, pubkey_blob: &[u8], data: &[u8], flags: u32) -> Result<Vec<u8>, String> {
        let req = encode_sign_request(pubkey_blob, data, flags);
        let resp = self.send_message(&req).await?;
        parse_sign_response(&resp)
    }

    /// Sends a raw agent wire message and awaits the framed response.
    async fn send_message(&mut self, msg: &[u8]) -> Result<Vec<u8>, String> {
        match &mut self.backend {
            #[cfg(windows)]
            AgentBackend::NamedPipe(pipe) => {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let len = msg.len() as u32;
                pipe.write_all(&len.to_be_bytes()).await.map_err(|e| format!("Named pipe write len error: {e}"))?;
                pipe.write_all(msg).await.map_err(|e| format!("Named pipe write payload error: {e}"))?;
                pipe.flush().await.map_err(|e| format!("Named pipe flush error: {e}"))?;

                let mut len_buf = [0u8; 4];
                pipe.read_exact(&mut len_buf).await.map_err(|e| format!("Named pipe read len error: {e}"))?;
                let resp_len = u32::from_be_bytes(len_buf) as usize;
                if resp_len > 256 * 1024 {
                    return Err(format!("SSH agent response too large: {resp_len} bytes"));
                }
                let mut resp_buf = vec![0u8; resp_len];
                pipe.read_exact(&mut resp_buf).await.map_err(|e| format!("Named pipe read payload error: {e}"))?;
                Ok(resp_buf)
            }
            #[cfg(unix)]
            AgentBackend::Unix(stream) => {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let len = msg.len() as u32;
                stream.write_all(&len.to_be_bytes()).await.map_err(|e| format!("Unix socket write len error: {e}"))?;
                stream.write_all(msg).await.map_err(|e| format!("Unix socket write payload error: {e}"))?;
                stream.flush().await.map_err(|e| format!("Unix socket flush error: {e}"))?;

                let mut len_buf = [0u8; 4];
                stream.read_exact(&mut len_buf).await.map_err(|e| format!("Unix socket read len error: {e}"))?;
                let resp_len = u32::from_be_bytes(len_buf) as usize;
                if resp_len > 256 * 1024 {
                    return Err(format!("SSH agent response too large: {resp_len} bytes"));
                }
                let mut resp_buf = vec![0u8; resp_len];
                stream.read_exact(&mut resp_buf).await.map_err(|e| format!("Unix socket read payload error: {e}"))?;
                Ok(resp_buf)
            }
            #[cfg(windows)]
            AgentBackend::Pageant => {
                let msg_len = msg.len();
                if msg_len + 4 > pageant_ffi::AGENT_MAX_MSGLEN {
                    return Err(format!("Message exceeds Pageant buffer size limit: {msg_len} bytes"));
                }
                let count = REQUEST_COUNTER.fetch_add(1, Ordering::SeqCst);
                let map_name = format!("FireSendPageant_{}_{}\0", std::process::id(), count);

                unsafe {
                    let hwnd = pageant_ffi::FindWindowA(c"Pageant".as_ptr().cast(), c"Pageant".as_ptr().cast());
                    if hwnd.is_null() {
                        return Err("Pageant window not found".into());
                    }

                    let h_map = pageant_ffi::CreateFileMappingA(
                        pageant_ffi::INVALID_HANDLE_VALUE,
                        std::ptr::null_mut(),
                        pageant_ffi::PAGE_READWRITE,
                        0,
                        pageant_ffi::AGENT_MAX_MSGLEN as u32,
                        map_name.as_ptr(),
                    );
                    if h_map.is_null() || h_map == pageant_ffi::INVALID_HANDLE_VALUE {
                        return Err("CreateFileMappingA failed for Pageant communication".into());
                    }

                    let ptr = pageant_ffi::MapViewOfFile(
                        h_map,
                        pageant_ffi::FILE_MAP_WRITE,
                        0,
                        0,
                        pageant_ffi::AGENT_MAX_MSGLEN,
                    );
                    if ptr.is_null() {
                        pageant_ffi::CloseHandle(h_map);
                        return Err("MapViewOfFile failed for Pageant communication".into());
                    }

                    // Write 4-byte big-endian length + payload
                    let len_bytes = (msg_len as u32).to_be_bytes();
                    std::ptr::copy_nonoverlapping(len_bytes.as_ptr(), ptr as *mut u8, 4);
                    std::ptr::copy_nonoverlapping(msg.as_ptr(), (ptr as *mut u8).add(4), msg_len);

                    let cds = pageant_ffi::COPYDATASTRUCT {
                        dwData: pageant_ffi::AGENT_COPYDATA_ID,
                        cbData: map_name.len() as u32,
                        lpData: map_name.as_ptr() as *mut c_void,
                    };

                    let result = pageant_ffi::SendMessageA(hwnd, pageant_ffi::WM_COPYDATA, 0, &cds as *const _);
                    if result == 0 {
                        pageant_ffi::UnmapViewOfFile(ptr);
                        pageant_ffi::CloseHandle(h_map);
                        return Err("Pageant WM_COPYDATA message was rejected or timed out".into());
                    }

                    let mut resp_len_bytes = [0u8; 4];
                    std::ptr::copy_nonoverlapping(ptr as *const u8, resp_len_bytes.as_mut_ptr(), 4);
                    let resp_len = u32::from_be_bytes(resp_len_bytes) as usize;

                    if resp_len + 4 > pageant_ffi::AGENT_MAX_MSGLEN {
                        pageant_ffi::UnmapViewOfFile(ptr);
                        pageant_ffi::CloseHandle(h_map);
                        return Err(format!("Pageant response length {resp_len} exceeds buffer"));
                    }

                    let mut resp = vec![0u8; resp_len];
                    std::ptr::copy_nonoverlapping((ptr as *const u8).add(4), resp.as_mut_ptr(), resp_len);

                    pageant_ffi::UnmapViewOfFile(ptr);
                    pageant_ffi::CloseHandle(h_map);

                    Ok(resp)
                }
            }
            #[allow(unreachable_patterns)]
            _ => Err("No active SSH agent backend configured".to_string()),
        }
    }
}

pub fn encode_request_identities() -> Vec<u8> {
    vec![SSH2_AGENTC_REQUEST_IDENTITIES]
}

pub fn encode_sign_request(pubkey_blob: &[u8], data: &[u8], flags: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 4 + pubkey_blob.len() + 4 + data.len() + 4);
    out.push(SSH2_AGENTC_SIGN_REQUEST);
    out.extend_from_slice(&(pubkey_blob.len() as u32).to_be_bytes());
    out.extend_from_slice(pubkey_blob);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(&flags.to_be_bytes());
    out
}

pub fn parse_identities_answer(body: &[u8]) -> Result<Vec<AgentIdentity>, String> {
    if body.is_empty() {
        return Err("Empty response from SSH agent".into());
    }
    let msg_type = body[0];
    if msg_type == SSH2_AGENT_FAILURE {
        return Err("SSH agent returned FAILURE (request rejected)".into());
    }
    if msg_type != SSH2_AGENT_IDENTITIES_ANSWER {
        return Err(format!("Unexpected agent message type: {msg_type} (expected {SSH2_AGENT_IDENTITIES_ANSWER})"));
    }

    let mut cursor = 1;
    if cursor + 4 > body.len() {
        return Err("Truncated agent identities answer (missing count)".into());
    }
    let count = u32::from_be_bytes(body[cursor..cursor + 4].try_into().unwrap()) as usize;
    cursor += 4;

    let mut identities = Vec::with_capacity(count);
    for _ in 0..count {
        if cursor + 4 > body.len() {
            return Err("Truncated agent key blob length".into());
        }
        let key_len = u32::from_be_bytes(body[cursor..cursor + 4].try_into().unwrap()) as usize;
        cursor += 4;

        if cursor + key_len > body.len() {
            return Err("Truncated agent key blob".into());
        }
        let pubkey_blob = body[cursor..cursor + key_len].to_vec();
        cursor += key_len;

        if cursor + 4 > body.len() {
            return Err("Truncated agent comment length".into());
        }
        let comment_len = u32::from_be_bytes(body[cursor..cursor + 4].try_into().unwrap()) as usize;
        cursor += 4;

        if cursor + comment_len > body.len() {
            return Err("Truncated agent comment string".into());
        }
        let comment = String::from_utf8_lossy(&body[cursor..cursor + comment_len]).to_string();
        cursor += comment_len;

        identities.push(AgentIdentity {
            pubkey_blob,
            comment,
        });
    }

    Ok(identities)
}

pub fn parse_sign_response(body: &[u8]) -> Result<Vec<u8>, String> {
    if body.is_empty() {
        return Err("Empty response from SSH agent on sign request".into());
    }
    let msg_type = body[0];
    if msg_type == SSH2_AGENT_FAILURE {
        return Err("SSH agent returned FAILURE on sign request (key unavailable or locked)".into());
    }
    if msg_type != SSH2_AGENT_SIGN_RESPONSE {
        return Err(format!("Unexpected agent message type: {msg_type} (expected {SSH2_AGENT_SIGN_RESPONSE})"));
    }

    let mut cursor = 1;
    if cursor + 4 > body.len() {
        return Err("Truncated agent sign response (missing length)".into());
    }
    let sig_len = u32::from_be_bytes(body[cursor..cursor + 4].try_into().unwrap()) as usize;
    cursor += 4;

    if cursor + sig_len > body.len() {
        return Err("Truncated signature blob in agent sign response".into());
    }

    Ok(body[cursor..cursor + sig_len].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_agent_wire_request_identities_framing() {
        let req = encode_request_identities();
        assert_eq!(req, vec![SSH2_AGENTC_REQUEST_IDENTITIES]);
    }

    #[test]
    fn test_agent_wire_sign_request_framing() {
        let pubkey = b"dummy-key-blob";
        let data = b"challenge-to-sign";
        let req = encode_sign_request(pubkey, data, SSH_AGENT_RSA_SHA2_512);

        assert_eq!(req[0], SSH2_AGENTC_SIGN_REQUEST);
        let key_len = u32::from_be_bytes(req[1..5].try_into().unwrap()) as usize;
        assert_eq!(key_len, pubkey.len());
        assert_eq!(&req[5..5 + key_len], pubkey);

        let data_offset = 5 + key_len;
        let data_len = u32::from_be_bytes(req[data_offset..data_offset + 4].try_into().unwrap()) as usize;
        assert_eq!(data_len, data.len());
        assert_eq!(&req[data_offset + 4..data_offset + 4 + data_len], data);

        let flags_offset = data_offset + 4 + data_len;
        let flags = u32::from_be_bytes(req[flags_offset..flags_offset + 4].try_into().unwrap());
        assert_eq!(flags, SSH_AGENT_RSA_SHA2_512);
    }

    #[test]
    fn test_agent_parse_identities_answer() {
        let mut mock_resp = Vec::new();
        mock_resp.push(SSH2_AGENT_IDENTITIES_ANSWER);
        mock_resp.extend_from_slice(&2u32.to_be_bytes()); // 2 keys

        // Key 1
        let k1 = b"ssh-ed25519-key-bytes";
        let c1 = b"user@workstation";
        mock_resp.extend_from_slice(&(k1.len() as u32).to_be_bytes());
        mock_resp.extend_from_slice(k1);
        mock_resp.extend_from_slice(&(c1.len() as u32).to_be_bytes());
        mock_resp.extend_from_slice(c1);

        // Key 2
        let k2 = b"rsa-sha2-key-bytes";
        let c2 = b"backup-identity";
        mock_resp.extend_from_slice(&(k2.len() as u32).to_be_bytes());
        mock_resp.extend_from_slice(k2);
        mock_resp.extend_from_slice(&(c2.len() as u32).to_be_bytes());
        mock_resp.extend_from_slice(c2);

        let identities = parse_identities_answer(&mock_resp).unwrap();
        assert_eq!(identities.len(), 2);
        assert_eq!(identities[0].pubkey_blob, k1);
        assert_eq!(identities[0].comment, "user@workstation");
        assert_eq!(identities[1].pubkey_blob, k2);
        assert_eq!(identities[1].comment, "backup-identity");
    }

    #[test]
    fn test_agent_parse_sign_response() {
        let mut mock_resp = Vec::new();
        mock_resp.push(SSH2_AGENT_SIGN_RESPONSE);
        let sig = b"ssh-rsa-valid-signature-bytes";
        mock_resp.extend_from_slice(&(sig.len() as u32).to_be_bytes());
        mock_resp.extend_from_slice(sig);

        let parsed_sig = parse_sign_response(&mock_resp).unwrap();
        assert_eq!(parsed_sig, sig);
    }

    #[test]
    fn test_agent_failure_handling() {
        let fail_resp = vec![SSH2_AGENT_FAILURE];
        let err = parse_identities_answer(&fail_resp).unwrap_err();
        assert!(err.contains("FAILURE"), "Expected FAILURE error, got: {err}");

        let err2 = parse_sign_response(&fail_resp).unwrap_err();
        assert!(err2.contains("FAILURE"), "Expected FAILURE error, got: {err2}");
    }
}
