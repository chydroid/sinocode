# 模拟完整的 update_install 流程，直接用当前代码构建并测试
$tmpDir = "$env:TEMP\cncoder_test_update_full"
Remove-Item -Recurse -Force $tmpDir -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Path $tmpDir | Out-Null

# 写 pending.json（模拟已下载 304）
$pendingJson = @"
{
  "version": "1.0.304",
  "exe_path": "C:\\fakepath\\CnCoder_setup.exe",
  "exe_size": 12345,
  "install_dir": "$tmpDir",
  "need_gui": true,
  "need_cli": false,
  "cli_zip_path": "",
  "cli_zip_size": 0,
  "created_at": 1726300000000
}
"@
Set-Content -Path "$tmpDir\update_pending.json" -Value $pendingJson

# 写 install_update.cmd（模拟真实安装器的 .cmd 脚本）
$cmdScript = @"
@echo off
echo [%time%] cmd: waiting 3s >> "%TEMP%\cncoder_full_test.log"
ping -n 4 127.0.0.1 >nul
echo [%time%] cmd: creating marker >> "%TEMP%\cncoder_full_test.log"
echo SUCCESS > "$tmpDir\install_complete_marker.txt"
echo [%time%] cmd: DONE >> "%TEMP%\cncoder_full_test.log"
"@
$cmdPath = "$tmpDir\install_update.cmd"
Set-Content -Path $cmdPath -Value $cmdScript

# 清空日志
Remove-Item "$env:TEMP\cncoder_full_test.log" -ErrorAction SilentlyContinue
Remove-Item "$env:TEMP\cncoder_install_debug.log" -ErrorAction SilentlyContinue

Write-Output "=== Simulating PowerShell Start-Process (the NEW approach) ==="
Write-Output "Script path: $cmdPath"

# 测试 PowerShell 直接调用（模拟 Rust 里会做的事）
$escapedPath = $cmdPath -replace "'", "''"
$escapedDir = $tmpDir -replace "'", "''"
$psCmd = "Start-Process -FilePath 'cmd.exe' -ArgumentList '/c $escapedPath' -WorkingDirectory '$escapedDir' -WindowStyle Hidden"
Write-Output "PS command: $psCmd"

powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -Command $psCmd

Write-Output "PowerShell spawn returned (non-blocking, cmd should be running)"

# 等 10 秒让 cmd 跑完
Write-Output "Waiting 10s for cmd to finish..."
Start-Sleep -Seconds 10

Write-Output ""
Write-Output "=== Results ==="
Write-Output "Marker file exists: $(Test-Path '$tmpDir\install_complete_marker.txt')"
if (Test-Path "$tmpDir\install_complete_marker.txt") {
    Write-Output "Marker content: $(Get-Content '$tmpDir\install_complete_marker.txt')"
}
Write-Output ""
Write-Output "=== Cmd log ==="
if (Test-Path "$env:TEMP\cncoder_full_test.log") {
    Get-Content "$env:TEMP\cncoder_full_test.log"
} else {
    Write-Output "NO LOG - cmd was killed!"
}
Write-Output ""
Write-Output "=== cmd processes still alive? ==="
Get-Process cmd -ErrorAction SilentlyContinue | Select-Object Id, StartTime | Format-Table
