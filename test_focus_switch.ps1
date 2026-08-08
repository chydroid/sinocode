# CnCoder focus switch test script
# Repeatedly switches focus to trigger WebView2 abort() crash

Add-Type @"
using System;
using System.Runtime.InteropServices;
using System.Diagnostics;

public class WindowHelper {
    [DllImport("user32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool SetForegroundWindow(IntPtr hWnd);

    [DllImport("user32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);

    [DllImport("user32.dll")]
    public static extern IntPtr GetDesktopWindow();

    [DllImport("user32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool IsIconic(IntPtr hWnd);

    public static bool BringWindowToFront(IntPtr hWnd) {
        if (IsIconic(hWnd)) {
            ShowWindow(hWnd, 9); // SW_RESTORE
        }
        return SetForegroundWindow(hWnd);
    }
}
"@

$processName = "cncoder-gui"
$maxSwitches = 50
$switchCount = 0

Write-Host "=== Focus Switch Test ===" -ForegroundColor Cyan
Write-Host "Waiting for app to start..."
Start-Sleep -Seconds 5

# Find process
$proc = Get-Process $processName -ErrorAction SilentlyContinue
if (-not $proc) {
    Write-Host "ERROR: Process $processName not found" -ForegroundColor Red
    exit 1
}

$cncoderHwnd = $proc.MainWindowHandle
Write-Host "Process ID: $($proc.Id)" -ForegroundColor Green
Write-Host "Window Handle: $cncoderHwnd" -ForegroundColor Green

if ($cncoderHwnd -eq [IntPtr]::Zero) {
    Write-Host "ERROR: MainWindowHandle is zero (window not ready)" -ForegroundColor Red
    exit 1
}

$desktopHwnd = [WindowHelper]::GetDesktopWindow()
Write-Host "Desktop handle: $desktopHwnd" -ForegroundColor Green

Write-Host "Starting focus switch test (max $maxSwitches)..." -ForegroundColor Yellow

while ($switchCount -lt $maxSwitches) {
    $switchCount++

    # Check process
    $proc = Get-Process $processName -ErrorAction SilentlyContinue
    if (-not $proc) {
        Write-Host "!!! CRASH detected after $switchCount focus switches !!!" -ForegroundColor Red -BackgroundColor Black

        $crashLog = "$env:APPDATA\cncoder\logs\crash.log"
        if (Test-Path $crashLog) {
            Write-Host "=== crash.log ===" -ForegroundColor Red
            Get-Content $crashLog -Tail 10
            Write-Host "=================" -ForegroundColor Red
        }

        $appLogs = Get-ChildItem "$env:APPDATA\cncoder\logs\*.log" -ErrorAction SilentlyContinue
        foreach ($log in $appLogs) {
            Write-Host "Log: $($log.Name) ($($log.Length) bytes)" -ForegroundColor Yellow
            if ($log.Length -gt 0) {
                $content = Get-Content $log.FullName -Tail 20
                Write-Host "--- last 20 lines ---"
                $content | ForEach-Object { Write-Host $_ }
            }
        }
        exit 1
    }

    $responding = $proc.Responding
    if (-not $responding) {
        Write-Host "!!! Process hung after $switchCount focus switches !!!" -ForegroundColor Red
        exit 1
    }

    Write-Host "Switch #$switchCount (OK, PID=$($proc.Id))" -ForegroundColor Gray

    # Switch to CnCoder
    [WindowHelper]::BringWindowToFront($cncoderHwnd) | Out-Null
    Start-Sleep -Milliseconds 300

    # Switch to desktop
    [WindowHelper]::SetForegroundWindow($desktopHwnd) | Out-Null
    Start-Sleep -Milliseconds 300

    # Check crash.log every 10 switches
    if ($switchCount % 10 -eq 0) {
        $crashLog = "$env:APPDATA\cncoder\logs\crash.log"
        if (Test-Path $crashLog) {
            Write-Host "WARNING: crash.log exists but process still running" -ForegroundColor Yellow
            $content = Get-Content $crashLog -Tail 5
            $content | ForEach-Object { Write-Host $_ }
        }
    }
}

Write-Host "=== TEST PASSED: $maxSwitches focus switches, no crash ===" -ForegroundColor Green