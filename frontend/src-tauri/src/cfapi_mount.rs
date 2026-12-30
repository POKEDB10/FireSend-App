use std::path::{Path, PathBuf};
use std::sync::Arc;
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;

#[cfg(windows)]
#[allow(non_camel_case_types, non_snake_case)]
#[allow(clippy::upper_case_acronyms)] // Win32 type names as the Windows API spells them
mod cldapi_ffi {
    use std::ffi::c_void;

    pub type HANDLE = *mut c_void;
    pub type HRESULT = i32;
    pub type LPCWSTR = *const u16;

    pub const S_OK: HRESULT = 0;
    pub const CF_HYDRATION_POLICY_FULL: u32 = 1;
    pub const CF_POPULATION_POLICY_ALWAYS_FULL: u32 = 1;
    pub const CF_INSYNC_POLICY_NONE: u32 = 0;
    pub const CF_HARDLINK_POLICY_NONE: u32 = 0;
    pub const CF_PLACEHOLDER_MANAGEMENT_POLICY_DEFAULT: u32 = 0;
    pub const CF_REGISTER_FLAG_NONE: u32 = 0;

    #[repr(C)]
    pub struct CF_SYNC_REGISTRATION {
        pub StructSize: u32,
        pub ProviderName: LPCWSTR,
        pub ProviderVersion: LPCWSTR,
        pub SyncRootIdentity: *const c_void,
        pub SyncRootIdentityLength: u32,
        pub FileIdentity: *const c_void,
        pub FileIdentityLength: u32,
        pub ProviderId: [u8; 16],
    }

    #[repr(C)]
    pub struct CF_SYNC_POLICIES {
        pub StructSize: u32,
        pub Hydration: u32,
        pub Population: u32,
        pub InSync: u32,
        pub HardLink: u32,
        pub PlaceholderManagement: u32,
    }

    #[link(name = "cldapi")]
    extern "system" {
        pub fn CfRegisterSyncRoot(
            SyncRootPath: LPCWSTR,
            Registration: *const CF_SYNC_REGISTRATION,
            Policies: *const CF_SYNC_POLICIES,
            RegisterFlags: u32,
        ) -> HRESULT;

        pub fn CfUnregisterSyncRoot(SyncRootPath: LPCWSTR) -> HRESULT;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CfapiMountInfo {
    pub profile_id: String,
    pub remote_path: String,
    pub local_mount_path: PathBuf,
    pub is_active: bool,
}

pub struct CfapiMountManager;

impl CfapiMountManager {
    /// Registers a local directory as a Windows Cloud Files Sync Root backed by remote SFTP.
    pub fn mount_remote_sync_root(
        profile_id: &str,
        remote_path: &str,
        local_mount_path: &Path,
    ) -> Result<CfapiMountInfo, String> {
        if !local_mount_path.exists() {
            std::fs::create_dir_all(local_mount_path)
                .map_err(|e| format!("Failed to create mount directory '{}': {e}", local_mount_path.display()))?;
        }

        #[cfg(windows)]
        unsafe {
            let wide_path: Vec<u16> = local_mount_path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            let provider_name: Vec<u16> = std::ffi::OsStr::new("FireSend Cloud Mount")
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            let provider_version: Vec<u16> = std::ffi::OsStr::new("0.3.1")
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            let identity_bytes = format!("{profile_id}:{remote_path}");
            let identity_wide: Vec<u16> = std::ffi::OsStr::new(&identity_bytes)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            let reg = cldapi_ffi::CF_SYNC_REGISTRATION {
                StructSize: std::mem::size_of::<cldapi_ffi::CF_SYNC_REGISTRATION>() as u32,
                ProviderName: provider_name.as_ptr(),
                ProviderVersion: provider_version.as_ptr(),
                SyncRootIdentity: identity_wide.as_ptr() as *const _,
                SyncRootIdentityLength: (identity_wide.len() * 2) as u32,
                FileIdentity: std::ptr::null(),
                FileIdentityLength: 0,
                ProviderId: [0u8; 16],
            };

            let policies = cldapi_ffi::CF_SYNC_POLICIES {
                StructSize: std::mem::size_of::<cldapi_ffi::CF_SYNC_POLICIES>() as u32,
                Hydration: cldapi_ffi::CF_HYDRATION_POLICY_FULL,
                Population: cldapi_ffi::CF_POPULATION_POLICY_ALWAYS_FULL,
                InSync: cldapi_ffi::CF_INSYNC_POLICY_NONE,
                HardLink: cldapi_ffi::CF_HARDLINK_POLICY_NONE,
                PlaceholderManagement: cldapi_ffi::CF_PLACEHOLDER_MANAGEMENT_POLICY_DEFAULT,
            };

            // Unregister first if previously registered
            let _ = cldapi_ffi::CfUnregisterSyncRoot(wide_path.as_ptr());

            let hr = cldapi_ffi::CfRegisterSyncRoot(
                wide_path.as_ptr(),
                &reg,
                &policies,
                cldapi_ffi::CF_REGISTER_FLAG_NONE,
            );

            if hr != cldapi_ffi::S_OK {
                return Err(format!("CfRegisterSyncRoot failed with HRESULT 0x{hr:08X}"));
            }
        }

        #[cfg(not(windows))]
        {
            let _ = (profile_id, remote_path);
            Err("Windows Cloud Filter API (cfapi.dll) is only supported on Windows".into())
        }

        #[cfg(windows)]
        {
            Ok(CfapiMountInfo {
                profile_id: profile_id.to_string(),
                remote_path: remote_path.to_string(),
                local_mount_path: local_mount_path.to_path_buf(),
                is_active: true,
            })
        }
    }

    /// Unregisters an active Windows Cloud Files Sync Root.
    pub fn unmount_sync_root(local_mount_path: &Path) -> Result<(), String> {
        #[cfg(windows)]
        unsafe {
            let wide_path: Vec<u16> = local_mount_path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            let hr = cldapi_ffi::CfUnregisterSyncRoot(wide_path.as_ptr());
            if hr != cldapi_ffi::S_OK {
                return Err(format!("CfUnregisterSyncRoot failed with HRESULT 0x{hr:08X}"));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = local_mount_path;
            Err("Windows Cloud Filter API (cfapi.dll) is only supported on Windows".into())
        }
    }

    /// Hydrates a remote chunk on-demand and writes it to the local placeholder.
    pub async fn cfapi_transfer_hydrated_chunk(
        state: &Arc<crate::state::AppState>,
        profile_id: &str,
        remote_file: &str,
        local_dest: &Path,
        offset: u64,
        length: usize,
    ) -> Result<usize, String> {
        let pool = crate::ssh::ensure_session_pool(state, profile_id)?;
        let mut stream = crate::russh_client::russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
        let req_id = crate::russh_client::next_req_id();
        let handle = crate::sftp_pipeline::sftp_open_remote_file_async(
            &mut stream,
            req_id,
            remote_file,
            crate::sftp_pipeline::SSH_FXF_READ,
        ).await?;

        let read_req_id = crate::russh_client::next_req_id();
        let chunk_data = crate::sftp_pipeline::sftp_read_remote_chunk_async(
            &mut stream,
            read_req_id,
            &handle,
            offset,
            length as u32,
        ).await?;

        use std::fs::OpenOptions;
        #[cfg(windows)]
        use std::os::windows::fs::FileExt;
        #[cfg(not(windows))]
        use std::os::unix::fs::FileExt;

        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(local_dest)
            .map_err(|e| format!("Failed to open local destination: {e}"))?;

        #[cfg(windows)]
        file.seek_write(&chunk_data, offset).map_err(|e| format!("Write failed: {e}"))?;
        #[cfg(not(windows))]
        file.write_at(&chunk_data, offset).map_err(|e| format!("Write failed: {e}"))?;

        let _ = crate::sftp_pipeline::sftp_close_remote_handle_async(&mut stream, crate::russh_client::next_req_id(), &handle).await;
        crate::russh_client::russh_pool_return_sftp(&pool, stream);

        Ok(chunk_data.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cfapi_mount_info_serialization() {
        let info = CfapiMountInfo {
            profile_id: "prof-123".into(),
            remote_path: "/var/log".into(),
            local_mount_path: PathBuf::from(r"C:\mounts\logs"),
            is_active: true,
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("prof-123"));
        assert!(json.contains("is_active\":true"));
    }
}
