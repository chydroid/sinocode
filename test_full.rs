use std::fs;
use std::process::Command;

fn main() {
    let log_dir = std::env::temp_dir();
    let log_path = log_dir.join("cncoder_full_test.log");
    let mut log = String::new();
    let step = |log: &mut String, s: &str| {
        log.push_str(&format!("[{:?}] {}\n", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), s));
        println!("STEP: {}", s);
    };
    
    step(&mut log, "1. START");
    
    let script_dir = log_dir.join("cncoder_test_updates");
    fs::create_dir_all(&script_dir).ok();
    let script_path = script_dir.join("install_update.cmd");
    fs::write(&script_path, r#"@echo off
echo [%time%] cmd started >> "%TEMP%\cncoder_full_test.log"
ping -n 5 127.0.0.1 >nul
echo [%time%] cmd survived >> "%TEMP%\cncoder_full_test.log"
"#).ok();
    step(&mut log, &format!("2. script: {}", script_path.display()));
    
    // 方法 A: ShellExecuteW
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(hwnd: *mut std::ffi::c_void, lp_op: *const u16, lp_file: *const u16, lp_params: *const u16, lp_dir: *const u16, n_show: i32) -> *mut std::ffi::c_void;
    }
    
    let verb = "open\0".encode_utf16().collect::<Vec<u16>>();
    let cmd_exe = "cmd.exe\0".encode_utf16().collect::<Vec<u16>>();
    let params = format!("/c \"{}\"\0", script_path.display()).encode_utf16().collect::<Vec<u16>>();
    let working_dir = format!("{}\0", script_dir.display()).encode_utf16().collect::<Vec<u16>>();
    
    unsafe {
        let ret = ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), cmd_exe.as_ptr(), params.as_ptr(), working_dir.as_ptr(), 0);
        step(&mut log, &format!("3A. ShellExecuteW returned {}", ret as isize));
    }
    
    // 方法 B: PowerShell Start-Process（最可靠）
    let ps_script = format!(
        "Start-Process -FilePath 'cmd.exe' -ArgumentList '/c \"{}\"' -WindowStyle Hidden",
        script_path.display()
    );
    step(&mut log, &format!("3B. PowerShell script: {}", ps_script));
    
    let ps_child = Command::new("powershell")
        .args(["-WindowStyle", "Hidden", "-Command", &ps_script])
        .spawn();
    match ps_child {
        Ok(_) => step(&mut log, "3B. PowerShell spawn OK"),
        Err(e) => step(&mut log, &format!("3B. PowerShell FAIL: {}", e)),
    }
    
    step(&mut log, "4. Sleeping 1s then exit...");
    fs::write(&log_path, &log).ok();
    
    std::thread::sleep(std::time::Duration::from_secs(1));
    std::process::exit(0);
}
