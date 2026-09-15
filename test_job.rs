// 关键测试：父进程在 Job Object 里时，ShellExecuteW 能否脱离？
// Tauri 进程通常在一个 nested Job 里（WebView2 会建 Job）
use std::process::Command;

fn main() {
    println!("=== Test: ShellExecuteW from within a Job Object ===");
    
    // 写脚本
    let tmp = std::env::temp_dir().join("cncoder_test_update2");
    std::fs::create_dir_all(&tmp).unwrap();
    let script = tmp.join("test_install2.cmd");
    std::fs::remove_file(std::env::temp_dir().join("cncoder_test2.log")).ok();
    
    std::fs::write(&script, r#"@echo off
echo [%time%] cmd started >> "%TEMP%\cncoder_test2.log"
ping -n 5 127.0.0.1 >nul
echo [%time%] cmd survived >> "%TEMP%\cncoder_test2.log"
"#).unwrap();
    
    // 创建 Job Object 并把自己加进去（模拟 Tauri 环境）
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *mut std::ffi::c_void, lp_name: *const u16) -> *mut std::ffi::c_void;
        fn AssignProcessToJobObject(h_job: *mut std::ffi::c_void, h_process: *mut std::ffi::c_void) -> i32;
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn CloseHandle(h: *mut std::ffi::c_void) -> i32;
    }
    
    unsafe {
        let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
        if job.is_null() {
            println!("CreateJobObject failed");
            return;
        }
        
        // 设置 JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x2000
        // 这是关键：如果 job 有 KILL_ON_JOB_CLOSE，job 对象被关闭时所有成员被杀
        // 但我们的 Job 不设这个标志，模拟 Tauri 的情况
        // (Tauri 的 job 通常没有 KILL_ON_JOB_CLOSE)
        
        let assigned = AssignProcessToJobObject(job, GetCurrentProcess());
        println!("Assigned to job: {}", assigned);
        
        // 现在用 ShellExecuteW spawn cmd
        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                hwnd: *mut std::ffi::c_void,
                lp_op: *const u16,
                lp_file: *const u16,
                lp_params: *const u16,
                lp_dir: *const u16,
                n_show: i32,
            ) -> *mut std::ffi::c_void;
        }
        
        let verb = "open\0".encode_utf16().collect::<Vec<u16>>();
        let cmd_path = "cmd.exe\0".encode_utf16().collect::<Vec<u16>>();
        let params = format!("/c \"{}\"\0", script.display()).encode_utf16().collect::<Vec<u16>>();
        let working_dir = format!("{}\0", tmp.display()).encode_utf16().collect::<Vec<u16>>();
        
        let ret = ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            cmd_path.as_ptr(),
            params.as_ptr(),
            working_dir.as_ptr(),
            0,
        );
        println!("ShellExecuteW returned: {}", ret as i32);
        
        std::thread::sleep(std::time::Duration::from_secs(2));
        
        // 先显式关 job handle（会不会把 cmd 一起杀？）
        println!("Closing job handle...");
        CloseHandle(job);
        
        println!("Parent exiting...");
        std::process::exit(0);
    }
}
