"""打包 CLI 产物为发布 zip（sinocode.exe + bin/rg.exe）。

不用 PowerShell Compress-Archive：本会话 PowerShell 工具无 stdout 返回且未产出文件。
zipfile 为标准库，产物结构与 skill 要求一致。
"""
import os
import zipfile

# 仓库根 = 本脚本所在目录。此前硬编码为 `E:\develop\sinocode`，
# 仓库迁到 D 盘后该路径不存在，脚本会以「缺少文件」失败且原因不直观。
ROOT = os.path.dirname(os.path.abspath(__file__))
# 版本号从 Cargo.toml 的 [workspace.package] 读取，**不要硬编码**。
# 硬编码的后果：本轮 VER 仍是 1.0.423，而实际构建的是 1.0.424 ——
# 产物文件名与内容不符，且要等到发版才可能发现。
def _read_version() -> str:
    cargo = os.path.join(ROOT, "Cargo.toml")
    in_ws = False
    with open(cargo, encoding="utf-8") as f:
        for line in f:
            t = line.strip()
            if t.startswith("["):
                in_ws = t == "[workspace.package]"
                continue
            if in_ws and t.startswith("version"):
                return t.split("=", 1)[1].strip().strip('"').strip("'")
    raise RuntimeError("未能在 Cargo.toml 的 [workspace.package] 找到 version")


VER = _read_version()
TMP = os.path.join(ROOT, "cli_pkg_tmp")
ZIP = os.path.join(ROOT, f"SinoCode_CLI_{VER}_x64.zip")

# 以仓库内已存在、校验过的源文件为准，不依赖 tmp 目录
EXE = os.path.join(ROOT, "target", "release", "sinocode.exe")
RG = os.path.join(ROOT, "resources", "bin", "rg.exe")

for p in (EXE, RG):
    if not os.path.isfile(p):
        raise SystemExit(f"缺少文件: {p}")

if os.path.exists(ZIP):
    os.remove(ZIP)

# arcname 决定包内路径：与旧包保持一致（根目录 exe + bin/rg.exe）
with zipfile.ZipFile(ZIP, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    z.write(EXE, "sinocode.exe")
    z.write(RG, "bin/rg.exe")

size = os.path.getsize(ZIP)
with zipfile.ZipFile(ZIP) as z:
    bad = z.testzip()
    names = z.namelist()

print(f"ZIP 生成: {os.path.basename(ZIP)}")
print(f"大小: {size:,} bytes ({size/1048576:.2f} MiB)")
print(f"完整性: {'OK' if bad is None else 'CORRUPT ' + bad}")
print("包内文件:")
for n in names:
    print(f"  {n}  ({z.getinfo(n).file_size:,} bytes)")

if os.path.isdir(TMP):
    import shutil

    shutil.rmtree(TMP)
    print("已清理 tmp 目录")
