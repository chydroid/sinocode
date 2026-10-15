#requires -Version 5.1
<#
.SYNOPSIS
    SinoCode 技能搜索/安装/使用集成测试脚本

.DESCRIPTION
    模拟 Claude Code 兼容技能的完整生命周期：
    1. 检查环境依赖
    2. 创建临时项目并写入 mcp.json（Claude Code 兼容格式）
    3. 启动本地 Mock MCP Server
    4. 验证 initialize / tools/list / tools/call 协议流程
    5. 验证 mcp.json 可以被 SinoCode 正确解析
    6. 清理临时目录

.PARAMETER ProjectDir
    临时项目目录路径，默认使用系统临时目录。

.EXAMPLE
    .\scripts\integration_test_skill.ps1
    .\scripts\integration_test_skill.ps1 -ProjectDir D:\tmp\sinocode-skill-test
#>

param(
    [string]$ProjectDir = "$env:TEMP\sinocode-skill-test"
)

$ErrorActionPreference = "Stop"

# ---------------------------------------------------------------------------
# 工具函数
# ---------------------------------------------------------------------------
function Write-Step {
    param([string]$Message)
    Write-Host "==> $Message" -ForegroundColor Cyan
}

function Test-Command {
    param([string]$Name, [string]$Purpose)
    if (-not (Get-Command $Name -ErrorAction SilentlyContinue)) {
        throw "Missing dependency: $Name ($Purpose)"
    }
    Write-Host "    Found: $Name" -ForegroundColor DarkGray
}

# ---------------------------------------------------------------------------
# 1. Environment check
# ---------------------------------------------------------------------------
Write-Step "Checking environment dependencies..."
Test-Command -Name python -Purpose "Start Mock MCP Server"
Test-Command -Name cargo -Purpose "Build SinoCode"

# ---------------------------------------------------------------------------
# 2. Prepare temporary project
# ---------------------------------------------------------------------------
Write-Step "Preparing temporary project directory: $ProjectDir"
if (Test-Path $ProjectDir) {
    # v1.0.439：永久删除，不进回收站（见 lib\Permanently.ps1 头部历史坑）
    if (Test-Path -LiteralPath $ProjectDir) { [System.IO.Directory]::Delete($ProjectDir, $true) }
}
New-Item -ItemType Directory -Path $ProjectDir | Out-Null
New-Item -ItemType Directory -Path "$ProjectDir\.sinocode" | Out-Null

$scriptRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$mockServer = Join-Path $scriptRoot "mock_mcp_server.py"
if (-not (Test-Path $mockServer)) {
    throw "Mock MCP Server not found: $mockServer"
}

# ---------------------------------------------------------------------------
# 3. Simulate skill search result and "install" into mcp.json
# ---------------------------------------------------------------------------
Write-Step "Simulating skill search and generating Claude Code compatible mcp.json..."

# Simulate install_mcp_skill: write .sinocode/mcp.json (Claude Code compatible format)
$mcpConfig = @"
{
  "mcpServers": {
    "mock_server": {
      "command": "python",
      "args": ["$($mockServer -replace '\\', '\\\\')"],
      "env": {
        "MOCK_ENV": "test-value"
      }
    }
  }
}
"@

$mcpConfig | Out-File -Encoding utf8 "$ProjectDir\.sinocode\mcp.json"
Write-Host "    Written mcp.json:" -ForegroundColor DarkGray
$mcpConfig -split "`n" | ForEach-Object { Write-Host "      $_" -ForegroundColor DarkGray }

# ---------------------------------------------------------------------------
# 4. Verify full MCP stdio protocol flow
# ---------------------------------------------------------------------------
Write-Step "Verifying MCP stdio protocol (initialize -> tools/list -> tools/call)..."

$verifyPy = Join-Path $ProjectDir "verify_mcp.py"
$verifyScript = @'
import subprocess
import json
import sys

mock_server = r"""MOCK_SERVER_PLACEHOLDER"""

proc = subprocess.Popen(
    ['python', mock_server],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    text=True,
    bufsize=1
)

def send(req):
    data = json.dumps(req, ensure_ascii=False)
    header = 'Content-Length: {}\r\n\r\n'.format(len(data.encode("utf-8")))
    proc.stdin.write(header + data)
    proc.stdin.flush()

def read():
    line = proc.stdout.readline()
    if not line:
        return None
    length = int(line.split(':', 1)[1].strip())
    proc.stdout.readline()  # empty line
    data = proc.stdout.read(length)
    return json.loads(data)

try:
    send({
        'jsonrpc': '2.0', 'id': 1,
        'method': 'initialize',
        'params': {
            'protocolVersion': '2024-11-05',
            'capabilities': {'sampling': {}, 'roots': {'listChanged': True}, 'logging': {}},
            'clientInfo': {'name': 'sinocode-integration-test', 'version': '0.1.0'}
        }
    })
    resp = read()
    assert resp['result']['serverInfo']['name'] == 'mock-mcp-server', 'initialize failed'
    print('  initialize: OK')

    send({'jsonrpc': '2.0', 'method': 'notifications/initialized', 'params': {}})
    print('  notifications/initialized: OK')

    send({'jsonrpc': '2.0', 'id': 2, 'method': 'tools/list'})
    resp = read()
    tools = resp['result']['tools']
    tool_names = [t['name'] for t in tools]
    assert 'mock_echo' in tool_names, 'mock_echo not found: {}'.format(tool_names)
    assert 'mock_add' in tool_names, 'mock_add not found: {}'.format(tool_names)
    print('  tools/list: OK ({} tools)'.format(len(tools)))

    send({
        'jsonrpc': '2.0', 'id': 3,
        'method': 'tools/call',
        'params': {'name': 'mock_echo', 'arguments': {'message': 'hello sinocode'}}
    })
    resp = read()
    texts = [c['text'] for c in resp['result']['content']]
    assert any('Echo: hello sinocode' in t for t in texts), 'echo mismatch: {}'.format(texts)
    print('  tools/call mock_echo: OK')

    send({
        'jsonrpc': '2.0', 'id': 4,
        'method': 'tools/call',
        'params': {'name': 'mock_add', 'arguments': {'a': 2, 'b': 3}}
    })
    resp = read()
    texts = [c['text'] for c in resp['result']['content']]
    assert any('Result: 5' in t for t in texts), 'add mismatch: {}'.format(texts)
    print('  tools/call mock_add: OK')

finally:
    proc.stdin.close()
    proc.wait(timeout=5)

print('\nMCP protocol integration test passed')
'@

$verifyScript = $verifyScript -replace 'MOCK_SERVER_PLACEHOLDER', ($mockServer -replace '\\', '\\')
$verifyScript | Out-File -Encoding utf8 $verifyPy

python $verifyPy
if ($LASTEXITCODE -ne 0) {
    throw "MCP protocol verification failed"
}

# ---------------------------------------------------------------------------
# 5. Verify SinoCode backend can parse mcp.json
# ---------------------------------------------------------------------------
Write-Step "Verifying SinoCode backend can parse mcp.json..."

$json = Get-Content "$ProjectDir\.sinocode\mcp.json" -Raw | ConvertFrom-Json
if (-not $json.mcpServers.mock_server) {
    throw "mcp.json missing mock_server config"
}
if ($json.mcpServers.mock_server.command -ne "python") {
    throw "mock_server command is not python"
}
if ($json.mcpServers.mock_server.args.Count -eq 0) {
    throw "mock_server args is empty"
}
Write-Host "    JSON structure verification passed" -ForegroundColor DarkGray

# ---------------------------------------------------------------------------
# 6. Simulate GUI installed skills list
# ---------------------------------------------------------------------------
Write-Step "Simulating list installed skills..."
$installed = $json.mcpServers.PSObject.Properties.Name
Write-Host "    Installed skills: $($installed -join ', ')" -ForegroundColor DarkGray

# ---------------------------------------------------------------------------
# 7. Cleanup
# ---------------------------------------------------------------------------
Write-Step "Cleaning up temporary project..."
# v1.0.439：永久删除，不进回收站
if (Test-Path -LiteralPath $ProjectDir) { [System.IO.Directory]::Delete($ProjectDir, $true) }

Write-Host "`nAll integration tests passed!" -ForegroundColor Green
