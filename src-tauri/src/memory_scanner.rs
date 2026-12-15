use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct WechatWindowStatus {
    pub supported: bool,
    pub online: bool,
    pub pid: u32,
    pub message: String,
}

#[cfg(target_os = "windows")]
mod win32 {
    use std::ffi::c_void;

    pub const PROCESS_VM_READ: u32 = 0x0010;
    pub const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
    pub const MEM_COMMIT: u32 = 0x1000;
    pub const PAGE_READONLY: u32 = 0x02;
    pub const PAGE_READWRITE: u32 = 0x04;
    pub const PAGE_EXECUTE_READ: u32 = 0x20;
    pub const PAGE_EXECUTE_READWRITE: u32 = 0x40;

    #[repr(C)]
    pub struct SYSTEM_INFO {
        pub w_processor_architecture: u16,
        pub w_reserved: u16,
        pub dw_page_size: u32,
        pub lp_minimum_application_address: *mut c_void,
        pub lp_maximum_application_address: *mut c_void,
        pub dw_active_processor_mask: usize,
        pub dw_number_of_processors: u32,
        pub dw_processor_type: u32,
        pub dw_allocation_granularity: u32,
        pub w_processor_level: u16,
        pub w_processor_revision: u16,
    }

    #[repr(C)]
    pub struct MEMORY_BASIC_INFORMATION {
        pub base_address: *mut c_void,
        pub allocation_base: *mut c_void,
        pub allocation_protect: u32,
        pub partition_id: u16,
        pub region_size: usize,
        pub state: u32,
        pub protect: u32,
        pub l_type: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> isize;
        pub fn GetWindowThreadProcessId(h_wnd: isize, lpdw_process_id: *mut u32) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> isize;
        pub fn GetSystemInfo(lp_system_info: *mut SYSTEM_INFO);
        pub fn VirtualQueryEx(
            h_process: isize,
            lp_address: *const c_void,
            lp_buffer: *mut MEMORY_BASIC_INFORMATION,
            dw_length: usize,
        ) -> usize;
        pub fn ReadProcessMemory(
            h_process: isize,
            lp_base_address: *const c_void,
            lp_buffer: *mut u8,
            n_size: usize,
            lp_number_of_bytes_read: *mut usize,
        ) -> i32;
        pub fn CloseHandle(h_object: isize) -> i32;
    }

    /// Boyer-Moore-Horspool AOB pattern matcher
    pub fn aob_scan(pattern: &[u8], buffer: &[u8]) -> Option<usize> {
        let pat_len = pattern.len();
        let buf_len = buffer.len();
        if pat_len == 0 || buf_len < pat_len {
            return None;
        }

        let mut bad_char_shift = [pat_len; 256];
        for i in 0..(pat_len - 1) {
            bad_char_shift[pattern[i] as usize] = pat_len - 1 - i;
        }

        let mut i = 0;
        while i + pat_len <= buf_len {
            let mut j = pat_len - 1;
            loop {
                if pattern[j] == buffer[i + j] {
                    if j == 0 {
                        return Some(i);
                    }
                    j -= 1;
                } else {
                    break;
                }
            }
            i += bad_char_shift[buffer[i + pat_len - 1] as usize];
        }
        None
    }

    pub fn find_tiduan_window_pid() -> Option<u32> {
        // "体锻打卡\0" in UTF-16LE
        let title_wide: Vec<u16> = "体锻打卡\0".encode_utf16().collect();
        unsafe {
            let hwnd = FindWindowW(std::ptr::null(), title_wide.as_ptr());
            if hwnd == 0 {
                return None;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 {
                None
            } else {
                Some(pid)
            }
        }
    }

    pub fn scan_process_for_user_id(pid: u32) -> Result<String, String> {
        // Pattern: `?{"data":"` -> [0x3F, 0x7B, 0x22, 0x64, 0x61, 0x74, 0x61, 0x22, 0x3A, 0x22]
        const PATTERN: &[u8] = &[0x3F, 0x7B, 0x22, 0x64, 0x61, 0x74, 0x61, 0x22, 0x3A, 0x22];
        const BUFFER_SIZE: usize = 65536;

        unsafe {
            let h_process = OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid);
            if h_process == 0 {
                return Err(format!(
                    "无法打开进程 (PID: {})，请尝试以管理员身份运行本程序",
                    pid
                ));
            }

            let mut sys_info: SYSTEM_INFO = std::mem::zeroed();
            GetSystemInfo(&mut sys_info);

            let mut addr = sys_info.lp_minimum_application_address as usize;
            let max_addr = sys_info.lp_maximum_application_address as usize;

            let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            let mbi_size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
            let mut buffer = vec![0u8; BUFFER_SIZE];
            let mut found_user_id: Option<String> = None;

            while addr < max_addr {
                let queried = VirtualQueryEx(
                    h_process,
                    addr as *const c_void,
                    &mut mbi,
                    mbi_size,
                );
                if queried != mbi_size {
                    break;
                }

                let is_committed = mbi.state == MEM_COMMIT;
                let readable = (mbi.protect & PAGE_READWRITE) != 0
                    || (mbi.protect & PAGE_READONLY) != 0
                    || (mbi.protect & PAGE_EXECUTE_READ) != 0
                    || (mbi.protect & PAGE_EXECUTE_READWRITE) != 0;

                if is_committed && readable {
                    let region_size = mbi.region_size;
                    let region_base = mbi.base_address as usize;
                    let mut offset = 0usize;

                    while offset < region_size {
                        let to_read = std::cmp::min(BUFFER_SIZE, region_size - offset);
                        let mut bytes_read = 0usize;
                        let ok = ReadProcessMemory(
                            h_process,
                            (region_base + offset) as *const c_void,
                            buffer.as_mut_ptr(),
                            to_read,
                            &mut bytes_read,
                        );

                        if ok != 0 && bytes_read > PATTERN.len() {
                            if let Some(pos) = aob_scan(PATTERN, &buffer[..bytes_read]) {
                                let target_addr = region_base + offset + pos + PATTERN.len();
                                let mut id_buf = [0u8; 32];
                                let mut id_read = 0usize;
                                let read_ok = ReadProcessMemory(
                                    h_process,
                                    target_addr as *const c_void,
                                    id_buf.as_mut_ptr(),
                                    32,
                                    &mut id_read,
                                );
                                if read_ok != 0 && id_read == 32 {
                                    if let Ok(s) = std::str::from_utf8(&id_buf) {
                                        let trimmed = s.trim_matches(char::from(0)).trim();
                                        if !trimmed.is_empty()
                                            && trimmed.chars().all(|c| c.is_ascii_graphic())
                                        {
                                            found_user_id = Some(trimmed.to_string());
                                            break;
                                        }
                                    }
                                }
                            }
                        } else {
                            break;
                        }
                        offset += to_read;
                    }
                }

                if found_user_id.is_some() {
                    break;
                }
                addr = (mbi.base_address as usize).saturating_add(mbi.region_size);
            }

            CloseHandle(h_process);

            match found_user_id {
                Some(uid) => Ok(uid),
                None => Err("已扫描「体锻打卡」进程内存，但未找到登录态特征码，请确认已在小程序内登录并刷新主页".to_string()),
            }
        }
    }
}

pub fn check_wechat_mini_program() -> WechatWindowStatus {
    #[cfg(target_os = "windows")]
    {
        if let Some(pid) = win32::find_tiduan_window_pid() {
            WechatWindowStatus {
                supported: true,
                online: true,
                pid,
                message: "已检测到「体锻打卡」微信小程序在线".to_string(),
            }
        } else {
            WechatWindowStatus {
                supported: true,
                online: false,
                pid: 0,
                message: "未检测到「体锻打卡」窗口，请先在电脑微信打开该小程序".to_string(),
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        WechatWindowStatus {
            supported: false,
            online: false,
            pid: 0,
            message: "macOS 因系统内存保护机制暂不支持自动读取微信进程，请直接手动输入账号 ID".to_string(),
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        WechatWindowStatus {
            supported: false,
            online: false,
            pid: 0,
            message: "当前平台暂不支持内存扫描抓取，请直接手动输入账号 ID".to_string(),
        }
    }
}

pub fn fetch_wechat_user_id() -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        let pid = win32::find_tiduan_window_pid()
            .ok_or_else(|| "未找到「体锻打卡」微信小程序窗口，请先打开且登录小程序".to_string())?;
        win32::scan_process_for_user_id(pid)
    }
    #[cfg(target_os = "macos")]
    {
        Err("macOS 因系统安全机制暂不支持自动内存抓取，请手动输入账号 ID".to_string())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Err("仅 Windows 版本支持自动内存抓取，请手动输入账号 ID".to_string())
    }
}
