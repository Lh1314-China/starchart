//! API key 存储：Windows 凭据管理器（OS keychain）。
//!
//! 明文 key 只在这个模块里短暂存在，写入后立即清零缓冲，且永远不进日志。
//! 数据库里只存「provider id」，不存 key 本身。

use crate::error::AppError;

pub fn target_name(provider_id: &str) -> String {
    format!("StarChart/provider/{provider_id}")
}

/// 写内存缓冲区清零（保守做法，避免 key 常驻堆内存）。
fn zeroize_bytes(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: 字节指针有效；用 volatile 防止优化器把清零删掉。
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
}

#[cfg(windows)]
mod imp {
    use super::{target_name, zeroize_bytes};
    use crate::error::AppError;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn last_error(operation: &str) -> AppError {
        let code = unsafe { GetLastError() };
        AppError::internal(format!("Windows 凭据管理器 {operation} 失败（错误码 {code}）"))
    }

    pub fn set(provider_id: &str, secret: &str) -> Result<(), AppError> {
        let mut target = wide(&target_name(provider_id));
        let mut user = wide("starchart");
        let mut blob = secret.as_bytes().to_vec();

        let credential = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            Comment: std::ptr::null_mut(),
            LastWritten: windows_sys::Win32::Foundation::FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: std::ptr::null_mut(),
            UserName: user.as_mut_ptr(),
        };

        // SAFETY: credential 指向下面存活的缓冲；Windows 只读取它。
        let ok = unsafe { CredWriteW(&credential, 0) };
        zeroize_bytes(&mut blob);
        if ok == 0 {
            return Err(last_error("写入"));
        }
        log::info!("已写入 Windows 凭据管理器（provider={provider_id}）");
        Ok(())
    }

    pub fn get(provider_id: &str) -> Result<Option<String>, AppError> {
        let target = wide(&target_name(provider_id));
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: 指针缓冲由 CredReadW 分配，下面用 CredFree 释放。
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            if code == ERROR_NOT_FOUND {
                return Ok(None);
            }
            return Err(AppError::internal(format!(
                "Windows 凭据管理器读取失败（错误码 {code}）"
            )));
        }

        // SAFETY: 成功时 credential 非空，结构体与 blob 在 CredFree 前有效。
        let (mut bytes, secret) = unsafe {
            let cred = &*credential;
            let blob_size = cred.CredentialBlobSize as usize;
            let blob = std::slice::from_raw_parts(cred.CredentialBlob, blob_size).to_vec();
            let secret = String::from_utf8(blob.clone());
            (blob, secret)
        };
        unsafe { CredFree(credential.cast()) };
        zeroize_bytes(&mut bytes);

        match secret {
            Ok(secret) => Ok(Some(secret)),
            Err(error) => Err(AppError::internal("凭据内容不是合法 UTF-8")
                .with_detail(error.to_string())),
        }
    }

    pub fn delete(provider_id: &str) -> Result<(), AppError> {
        let target = wide(&target_name(provider_id));
        let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            if code == ERROR_NOT_FOUND {
                return Ok(());
            }
            return Err(AppError::internal(format!(
                "Windows 凭据管理器删除失败（错误码 {code}）"
            )));
        }
        log::info!("已从 Windows 凭据管理器删除（provider={provider_id}）");
        Ok(())
    }

    pub fn exists(provider_id: &str) -> Result<bool, AppError> {
        Ok(get(provider_id)?.is_some())
    }
}

#[cfg(not(windows))]
mod imp {
    use crate::error::AppError;

    fn unsupported() -> AppError {
        AppError::unsupported("当前系统暂不支持系统凭据管理器（星图 M1 只支持 Windows）")
    }

    pub fn set(_provider_id: &str, _secret: &str) -> Result<(), AppError> {
        Err(unsupported())
    }
    pub fn get(_provider_id: &str) -> Result<Option<String>, AppError> {
        Err(unsupported())
    }
    pub fn delete(_provider_id: &str) -> Result<(), AppError> {
        Err(unsupported())
    }
    pub fn exists(_provider_id: &str) -> Result<bool, AppError> {
        Err(unsupported())
    }
}

pub fn set(provider_id: &str, secret: &str) -> Result<(), AppError> {
    imp::set(provider_id, secret)
}

pub fn get(provider_id: &str) -> Result<Option<String>, AppError> {
    imp::get(provider_id)
}

pub fn delete(provider_id: &str) -> Result<(), AppError> {
    imp::delete(provider_id)
}

pub fn exists(provider_id: &str) -> Result<bool, AppError> {
    imp::exists(provider_id)
}

/// 当前平台是否支持 keychain。M1 只支持 Windows。
pub fn is_supported() -> bool {
    cfg!(windows)
}
