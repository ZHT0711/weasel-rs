//! 仅允许本机用户连接的 Named Pipe 监听与客户端查询工具。

use std::{io, os::windows::io::AsRawHandle};

use tokio::{
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    sync::Mutex,
};

use crate::{
    bindings::{
        CloseHandle, GetNamedPipeClientProcessId, HANDLE, OpenProcess,
        PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
    windows_security::{LocalSecurityDescriptor, RuntimeIdentity, SecurityAttributes},
};

/// Windows 扩展长度路径支持的最大 UTF-16 code unit 数量。
const PROCESS_PATH_BUFFER_LEN: usize = 32_768;

/// Named Pipe 的访问控制策略。
#[derive(Clone, Copy, Debug)]
pub enum PipeAccess {
    /// 允许受限宿主（如低完整性或 App Package 进程）中的 TIP 连接。
    Input,
    /// 仅允许当前登录会话中的进程连接。
    Logon,
}

/// 本机 Named Pipe 监听器。
///
/// 监听器会始终保留一个待连接的管道实例，确保在客户端连接和交替期间管道名称不会被其他进程抢占。
pub struct PipeListener {
    name: String,
    access: PipeAccess,
    next: Mutex<Option<NamedPipeServer>>,
}

impl PipeListener {
    pub fn new(name: impl Into<String>, access: PipeAccess) -> Self {
        Self {
            name: name.into(),
            access,
            next: Mutex::new(None),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// 预先创建首个管道实例以占用管道名称，但不等待客户端连接；重复调用时为幂等操作。
    pub async fn bind(&self) -> io::Result<()> {
        let mut next = self.next.lock().await;
        if next.is_none() {
            *next = Some(self.create_instance(true)?);
        }
        Ok(())
    }

    /// 等待并接受一个客户端连接。
    ///
    /// 该操作对异步取消安全：取消等待时，正在等待连接的管道实例会保留在监听器内部而不会被丢弃。
    pub async fn accept(&self) -> io::Result<NamedPipeServer> {
        let mut next = self.next.lock().await;
        let waiting = match next.take() {
            Some(waiting) => next.insert(waiting),
            None => next.insert(self.create_instance(true)?),
        };
        waiting.connect().await?;
        let replacement = self.create_instance(false)?;
        Ok(std::mem::replace(waiting, replacement))
    }

    fn create_instance(&self, first: bool) -> io::Result<NamedPipeServer> {
        let identity = RuntimeIdentity::current()?;
        let descriptor = match self.access {
            PipeAccess::Input => LocalSecurityDescriptor::for_input_pipe(&identity)?,
            PipeAccess::Logon => LocalSecurityDescriptor::for_named_pipe(&identity)?,
        };
        let mut attributes = descriptor.security_attributes();
        // SAFETY: `attributes` 与 `SECURITY_ATTRIBUTES` 具有相同的内存布局，其引用的 `descriptor`
        // 在本次同步调用期间始终有效；Windows 会在调用返回前复制安全描述符内容。
        unsafe {
            ServerOptions::new()
                .reject_remote_clients(true)
                .first_pipe_instance(first)
                .create_with_security_attributes_raw(
                    &self.name,
                    (&mut attributes as *mut SecurityAttributes).cast(),
                )
        }
    }
}

/// 查询并返回已连接客户端进程的可执行文件名。
pub fn client_executable(pipe: &NamedPipeServer) -> Option<String> {
    unsafe {
        let mut pid = 0;
        if !GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut pid).as_bool() {
            return None;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION as u32, false, pid);
        if process.0.is_null() {
            return None;
        }
        let mut path = [0u16; PROCESS_PATH_BUFFER_LEN];
        let mut len = path.len() as u32;
        let result = QueryFullProcessImageNameW(
            process,
            0,
            windows_strings::PWSTR(path.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        if !result.as_bool() {
            return None;
        }
        let path = String::from_utf16(path.get(..len as usize)?).ok()?;
        Some(path.rsplit(['\\', '/']).next()?.to_owned())
    }
}
