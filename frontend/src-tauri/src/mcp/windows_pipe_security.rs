use std::io;
use std::ffi::c_void;

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::io::FromRawHandle;

#[cfg(windows)]
#[allow(non_camel_case_types, non_snake_case)]
#[allow(clippy::upper_case_acronyms)] // Win32 type names as the Windows API spells them
mod win32 {
    use std::ffi::c_void;

    pub type HANDLE = *mut c_void;
    pub type BOOL = i32;
    pub type DWORD = u32;
    pub type LPWSTR = *mut u16;
    pub type LPCWSTR = *const u16;

    pub const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;
    pub const TOKEN_QUERY: DWORD = 0x0008;
    #[allow(non_upper_case_globals)]
    pub const TokenUser: u32 = 1;
    pub const SDDL_REVISION_1: DWORD = 1;

    pub const PIPE_ACCESS_DUPLEX: DWORD = 0x00000003;
    pub const FILE_FLAG_OVERLAPPED: DWORD = 0x40000000;
    pub const FILE_FLAG_FIRST_PIPE_INSTANCE: DWORD = 0x00080000;
    pub const PIPE_TYPE_BYTE: DWORD = 0x00000000;
    pub const PIPE_READMODE_BYTE: DWORD = 0x00000000;
    pub const PIPE_WAIT: DWORD = 0x00000000;
    pub const PIPE_UNLIMITED_INSTANCES: DWORD = 255;

    #[repr(C)]
    pub struct SID_AND_ATTRIBUTES {
        pub Sid: *mut c_void,
        pub Attributes: DWORD,
    }

    #[repr(C)]
    pub struct TOKEN_USER {
        pub User: SID_AND_ATTRIBUTES,
    }

    #[repr(C)]
    pub struct SECURITY_ATTRIBUTES {
        pub nLength: DWORD,
        pub lpSecurityDescriptor: *mut c_void,
        pub bInheritHandle: BOOL,
    }

    #[link(name = "advapi32")]
    extern "system" {
        pub fn OpenProcessToken(ProcessHandle: HANDLE, DesiredAccess: DWORD, TokenHandle: *mut HANDLE) -> BOOL;
        pub fn GetTokenInformation(
            TokenHandle: HANDLE,
            TokenInformationClass: u32,
            TokenInformation: *mut c_void,
            TokenInformationLength: DWORD,
            ReturnLength: *mut DWORD,
        ) -> BOOL;
        pub fn ConvertSidToStringSidW(Sid: *mut c_void, StringSid: *mut LPWSTR) -> BOOL;
        pub fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            StringSecurityDescriptor: LPCWSTR,
            StringSDRevision: DWORD,
            SecurityDescriptor: *mut *mut c_void,
            SecurityDescriptorSize: *mut DWORD,
        ) -> BOOL;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetCurrentProcess() -> HANDLE;
        pub fn LocalFree(hMem: *mut c_void) -> *mut c_void;
        pub fn CloseHandle(hObject: HANDLE) -> BOOL;
        pub fn CreateNamedPipeW(
            lpName: LPCWSTR,
            dwOpenMode: DWORD,
            dwPipeMode: DWORD,
            nMaxInstances: DWORD,
            nOutBufferSize: DWORD,
            nInBufferSize: DWORD,
            nDefaultTimeOut: DWORD,
            lpSecurityAttributes: *const SECURITY_ATTRIBUTES,
        ) -> HANDLE;
    }
}

/// Retrieves the current process user's SID as a string (e.g. "S-1-5-21-...").
pub fn get_current_user_sid() -> Option<String> {
    #[cfg(windows)]
    unsafe {
        let mut h_token: win32::HANDLE = std::ptr::null_mut();
        if win32::OpenProcessToken(win32::GetCurrentProcess(), win32::TOKEN_QUERY, &mut h_token) == 0 {
            return None;
        }

        let mut ret_len: win32::DWORD = 0;
        let _ = win32::GetTokenInformation(h_token, win32::TokenUser, std::ptr::null_mut(), 0, &mut ret_len);
        if ret_len == 0 {
            win32::CloseHandle(h_token);
            return None;
        }

        let mut buf = vec![0u8; ret_len as usize];
        if win32::GetTokenInformation(
            h_token,
            win32::TokenUser,
            buf.as_mut_ptr() as *mut c_void,
            ret_len,
            &mut ret_len,
        ) == 0 {
            win32::CloseHandle(h_token);
            return None;
        }

        let token_user = &*(buf.as_ptr() as *const win32::TOKEN_USER);
        let mut str_sid: win32::LPWSTR = std::ptr::null_mut();
        if win32::ConvertSidToStringSidW(token_user.User.Sid, &mut str_sid) == 0 || str_sid.is_null() {
            win32::CloseHandle(h_token);
            return None;
        }

        let mut len = 0;
        while *str_sid.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(str_sid, len);
        let sid_string = String::from_utf16_lossy(slice);

        win32::LocalFree(str_sid as *mut c_void);
        win32::CloseHandle(h_token);

        Some(sid_string)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Generates a hardened SDDL string with MIC Medium Mandatory Label:
/// D:P(D;;GA;;;AN)(D;;GA;;;BG)(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{user_sid})S:(ML;;NW;;;ME)
pub fn build_hardened_pipe_sddl() -> String {
    let user_sid = get_current_user_sid().unwrap_or_else(|| "OW".to_string());
    format!("D:P(D;;GA;;;AN)(D;;GA;;;BG)(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{user_sid})S:(ML;;NW;;;ME)")
}

/// Creates a hardened Windows Named Pipe server with MIC Medium Mandatory Label SDDL.
/// Windows only: the one caller (`mcp/mod.rs`) uses a Unix socket elsewhere.
#[cfg(windows)]
pub fn create_hardened_named_pipe_server(
    pipe_name: &str,
    first_instance: bool,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    unsafe {
        let wide_name: Vec<u16> = std::ffi::OsStr::new(pipe_name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let sddl = build_hardened_pipe_sddl();
        let wide_sddl: Vec<u16> = std::ffi::OsStr::new(&sddl)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let mut p_sec_desc: *mut c_void = std::ptr::null_mut();
        let mut sd_size: win32::DWORD = 0;
        let conv_res = win32::ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide_sddl.as_ptr(),
            win32::SDDL_REVISION_1,
            &mut p_sec_desc,
            &mut sd_size,
        );

        let sec_attr = if conv_res != 0 && !p_sec_desc.is_null() {
            Some(win32::SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<win32::SECURITY_ATTRIBUTES>() as win32::DWORD,
                lpSecurityDescriptor: p_sec_desc,
                bInheritHandle: 0,
            })
        } else {
            None
        };

        let mut open_mode = win32::PIPE_ACCESS_DUPLEX | win32::FILE_FLAG_OVERLAPPED;
        if first_instance {
            open_mode |= win32::FILE_FLAG_FIRST_PIPE_INSTANCE;
        }

        let pipe_mode = win32::PIPE_TYPE_BYTE | win32::PIPE_READMODE_BYTE | win32::PIPE_WAIT;
        let buf_size = 65536;

        let p_sec_attr = match &sec_attr {
            Some(sa) => sa as *const win32::SECURITY_ATTRIBUTES,
            None => std::ptr::null(),
        };

        let h_pipe = win32::CreateNamedPipeW(
            wide_name.as_ptr(),
            open_mode,
            pipe_mode,
            win32::PIPE_UNLIMITED_INSTANCES,
            buf_size,
            buf_size,
            5000,
            p_sec_attr,
        );

        if !p_sec_desc.is_null() {
            win32::LocalFree(p_sec_desc);
        }

        if h_pipe == win32::INVALID_HANDLE_VALUE || h_pipe.is_null() {
            return Err(io::Error::last_os_error());
        }

        tokio::net::windows::named_pipe::NamedPipeServer::from_raw_handle(h_pipe as std::os::windows::io::RawHandle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hardened_sddl_format() {
        let sddl = build_hardened_pipe_sddl();
        assert!(sddl.starts_with("D:P"));
        assert!(sddl.contains("(D;;GA;;;AN)")); // Deny Anonymous
        assert!(sddl.contains("(D;;GA;;;BG)")); // Deny Builtin Guests
        assert!(sddl.contains("(D;;GA;;;NU)")); // Deny Network Users
        assert!(sddl.contains("(A;;GA;;;SY)")); // Allow System
        assert!(sddl.contains("(A;;GA;;;BA)")); // Allow Admins
        assert!(sddl.ends_with("S:(ML;;NW;;;ME)")); // MIC Medium Integrity
    }

    #[cfg(windows)]
    #[test]
    fn test_get_current_user_sid() {
        let sid = get_current_user_sid();
        assert!(sid.is_some(), "Current user SID must be retrievable on Windows");
        let sid_str = sid.unwrap();
        assert!(sid_str.starts_with("S-1-"), "SID string format must start with S-1-, got: {sid_str}");
    }
}
