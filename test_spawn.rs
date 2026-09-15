// 模拟 install_update 的完整流程，看 cmd.exe 到底能不能活下来
// 编译：rustc test_spawn.rs -o test_spawn.exe
// 运行：test_spawn.exe
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("=== Test: ShellExecuteW 脱离 Job Object ===");
    
    // 1) 写一个测试 .cmd 脚本（放到 temp 目录）
    let tmp = std::env::temp_dir().join("cncoder_test_update");
    std::fs::create_dir_all(&tmp).unwrap();
    let script = tmp.join("test_install.cmd");
    
    let script_content = r#"@echo off
echo [%time%] cmd started >> "%TEMP%\cncoder_test.log"
ping -n 5 127.0.0.1 >nul
echo [%time%] cmd survived 5s after parent exit >> "%TEMP%\cncoder_test.log"
echo [%time%] cmd DONE >> "%TEMP%\cncoder_test.log"
"#;
    std::fs::write(&script, script_content).unwrap();
    println!("Script written to: {}", script.display());
    
    // 清空之前的日志
    let log_path = std::env::temp_dir().join("cncoder_test.log");
    let _ = std::fs::remove_file(&log_path);
    
    // 2) 用 ShellExecuteW spawn（SW_HIDE）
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
    
    unsafe {
        let ret = ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            cmd_path.as_ptr(),
            params.as_ptr(),
            working_dir.as_ptr(),
            0, // SW_HIDE
        );
        let code = ret as i32;
        println!("ShellExecuteW returned: {}", code);
        if code <= 32 {
            #[link(name = "kernel32")]
            extern "system" { fn GetLastError() -> u32; }
            let err = GetLastError();
            println!("GetLastError: {}", err);
            println!("FAILED to spawn cmd!");
            return;
        }
    }
    
    println!("cmd.exe spawned via ShellExecuteW");
    println!("Now sleeping 2s then calling process::exit(0)...");
    
    // 3) 模拟主进程退出
    std::thread::sleep(std::time::Duration::from_secs(2));
    
    println!("Calling std::process::exit(0)...");
    std::process::exit(0);
}
