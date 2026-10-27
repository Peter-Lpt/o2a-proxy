<#
.SYNOPSIS
  清除目录/文件上的显式「完整性标签」（Mandatory Label），修复因进程被降为
  Medium 完整性级别而导致的托盘图标不显示 / WebView2 拒绝访问。

.DESCRIPTION
  症状：程序能启动、进程也活着，但
    - Windows 通知区域（系统托盘）里看不到图标，
    - 或者日志里出现 `failed to create webview: WebView2 error: WindowsError(
      Error { code: HRESULT(0x80070005), message: "拒绝访问。" })`。

  原因：可执行文件**或它所在的目录**被附加了显式的完整性标签，形如
      Mandatory Label\Medium Mandatory Level:(OI)(CI)(NW)
  Windows 在 CreateProcess 时按文件自身的 IL 建令牌，于是进程以 Medium 运行。
  当 explorer.exe 是 High 时（本机 UAC 提权账户下常见），跨完整性级别的
  `Shell_NotifyIconW(NIM_ADD)` 会被 UIPI 静默拒绝；同源的还有 Medium 进程
  访问不了 WebView2 的用户数据目录。tray-icon 0.24.2 在该调用失败后只留注释、
  仍返回 Ok（`src/platform_impl/windows/mod.rs:153`），应用侧完全静默。

  诊断：`icacls <路径>` —— 输出里出现 `Mandatory Label\` 行即为命中；
        `Get-Process o2a-desktop | % { whoami /groups }` 之类不可靠，
        本脚本的 -Report 用同一套 Win32 读取令牌 IL 给出进程侧结论。

  注意：`icacls` 只能**设置**完整性级别，没有「移除」语法；必须用
  `SetNamedSecurityInfoW` 配合 `LABEL_SECURITY_INFORMATION` 把 SACL 的标签项
  清空（pSacl 传 NULL 即删除标签）。

.PARAMETER Path
  要清理的路径，可传多个；目录会递归处理。缺省为仓库根（脚本所在仓库）。

.PARAMETER Report
  只报告现状，不做修改。

.PARAMETER ProcessName
  与 -Report 配合：额外打印这些进程当前的完整性级别。

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File desktop/scripts/fix-integrity-label.ps1 -Report

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File desktop/scripts/fix-integrity-label.ps1

.NOTES
  这是**环境修复**，不是构建步骤：标签通常由外部沙箱 / 安全软件 / 磁盘迁移工具
  加在目录上，普通 git clone 出来的仓库不会有。清掉之后重新构建即可；
  若标签被再次加回，重跑本脚本。
#>
[CmdletBinding()]
param(
  [string[]]$Path = @(),
  [switch]$Report,
  [string[]]$ProcessName = @('o2a-desktop', 'o2a-engine')
)

$ErrorActionPreference = 'Stop'

if ($Path.Count -eq 0) {
  $Path = @((Split-Path -Parent (Split-Path -Parent $PSScriptRoot)))   # desktop/scripts -> 仓库根
}

# ---- Win32：读/写 SACL 里的完整性标签 ----
if (-not ('O2aIntegrity' -as [type])) {
  Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class O2aIntegrity
{
    const int SE_FILE_OBJECT = 1;
    const uint LABEL_SECURITY_INFORMATION = 0x00000010;
    const uint READ_CONTROL = 0x00020000;
    const uint WRITE_DAC = 0x00040000;
    const uint ACCESS_SYSTEM_SECURITY = 0x01000000;

    [StructLayout(LayoutKind.Sequential)]
    struct ACL { public byte AclRevision; public byte Sbz1; public ushort AclSize; public ushort AceCount; public ushort Sbz2; }

    [StructLayout(LayoutKind.Sequential)]
    struct ACE_HEADER { public byte AceType; public byte AceFlags; public ushort AceSize; }

    // CharSet.Unicode 必须显式指定：缺省是 Ansi，W 版本会把 UTF-16 路径按 ANSI 传，
    // 含中文或过长的路径直接失败（GetLastError=203 ERROR_ENVVAR_NOT_FOUND）。
    [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern uint GetNamedSecurityInfoW(string name, int type, uint info,
        IntPtr psidOwner, IntPtr psidGroup, IntPtr pDacl, out IntPtr pSacl, out IntPtr ppSecurityDescriptor);

    [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern uint SetNamedSecurityInfoW(string name, int type, uint info,
        IntPtr psidOwner, IntPtr psidGroup, IntPtr pDacl, IntPtr pSacl);

    [DllImport("kernel32.dll")]
    static extern IntPtr LocalFree(IntPtr h);

    /// <summary>返回该路径上的显式完整性标签 SID 字符串；无标签返回 null。</summary>
    public static string GetLabel(string path)
    {
        IntPtr sacl, sd;
        uint rc = GetNamedSecurityInfoW(path, SE_FILE_OBJECT,
            LABEL_SECURITY_INFORMATION, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, out sacl, out sd);
        if (rc != 0) throw new System.ComponentModel.Win32Exception((int)rc);
        try
        {
            if (sacl == IntPtr.Zero) return null;
            // SACL: ACL 头 -> 第 1 个 ACE（SYSTEM_MANDATORY_LABEL_ACE）-> SidStart
            var acl = (ACL)Marshal.PtrToStructure(sacl, typeof(ACL));
            if (acl.AceCount == 0) return null;
            IntPtr acePtr = new IntPtr(sacl.ToInt64() + Marshal.SizeOf(typeof(ACL)));
            var hdr = (ACE_HEADER)Marshal.PtrToStructure(acePtr, typeof(ACE_HEADER));
            int sidOffset = Marshal.SizeOf(typeof(ACE_HEADER)) + 4; // AceType+AceFlags+AceSize + Mask
            IntPtr sidPtr = new IntPtr(acePtr.ToInt64() + sidOffset);
            IntPtr str;
            if (!ConvertSidToStringSidW(sidPtr, out str)) return "<unparsable>";
            try { return Marshal.PtrToStringUni(str); }
            finally { LocalFree(str); }
        }
        finally { LocalFree(sd); }
    }

    /// <summary>删除该路径上的显式完整性标签（pSacl = NULL）。返回 Win32 错误码，0 = 成功。</summary>
    public static int ClearLabel(string path)
    {
        return (int)SetNamedSecurityInfoW(path, SE_FILE_OBJECT, LABEL_SECURITY_INFORMATION,
            IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero);
    }

    [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool ConvertSidToStringSidW(IntPtr sid, out IntPtr str);

    [DllImport("advapi32.dll", SetLastError = true)]
    static extern bool OpenProcessToken(IntPtr proc, uint access, out IntPtr token);

    [DllImport("advapi32.dll", SetLastError = true)]
    static extern bool GetTokenInformation(IntPtr token, int cls, IntPtr buf, int len, out int needed);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr OpenProcess(uint access, bool inherit, int pid);

    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr h);

    /// <summary>进程当前完整性级别 SID（TokenIntegrityLevel = 25）。</summary>
    public static string ProcessIntegrity(int pid)
    {
        IntPtr proc = OpenProcess(0x1000 /*PROCESS_QUERY_LIMITED_INFORMATION*/, false, pid);
        if (proc == IntPtr.Zero) return "<no access>";
        IntPtr token = IntPtr.Zero;
        try
        {
            if (!OpenProcessToken(proc, 0x0008 /*TOKEN_QUERY*/, out token)) return "<no token>";
            int needed;
            GetTokenInformation(token, 25, IntPtr.Zero, 0, out needed);
            IntPtr buf = Marshal.AllocHGlobal(needed);
            try
            {
                if (!GetTokenInformation(token, 25, buf, needed, out needed)) return "<query failed>";
                // TOKEN_MANDATORY_LABEL { SID_AND_ATTRIBUTES { PSID Sid; DWORD Attributes; } }
                IntPtr sidPtr = Marshal.ReadIntPtr(buf);
                IntPtr str;
                if (!ConvertSidToStringSidW(sidPtr, out str)) return "<unparsable>";
                try { return Marshal.PtrToStringUni(str); }
                finally { LocalFree(str); }
            }
            finally { Marshal.FreeHGlobal(buf); }
        }
        finally
        {
            if (token != IntPtr.Zero) CloseHandle(token);
            CloseHandle(proc);
        }
    }
}
'@
}

function Get-IntegrityName([string]$sid) {
  switch ($sid) {
    'S-1-16-0'     { 'Untrusted' }
    'S-1-16-4096'  { 'Low' }
    'S-1-16-8192'  { 'Medium' }
    'S-1-16-8448'  { 'MediumPlus' }
    'S-1-16-12288' { 'High' }
    'S-1-16-16384' { 'System' }
    default        { $sid }
  }
}

# ---- 进程侧现状（总是打印：进程 IL 与 explorer IL 的落差就是故障机理本身） ----
foreach ($n in $ProcessName) {
  foreach ($p in @(Get-Process -Name $n -ErrorAction SilentlyContinue)) {
    $sid = [O2aIntegrity]::ProcessIntegrity($p.Id)
    Write-Host ("  进程 {0} (pid={1}) 完整性={2} ({3})" -f $p.ProcessName, $p.Id, (Get-IntegrityName $sid), $sid)
  }
}
$explorer = @(Get-Process -Name explorer -ErrorAction SilentlyContinue) | Select-Object -First 1
if ($explorer) {
  $esid = [O2aIntegrity]::ProcessIntegrity($explorer.Id)
  Write-Host ("  进程 explorer (pid={0}) 完整性={1} ({2})" -f $explorer.Id, (Get-IntegrityName $esid), $esid)
}

# ---- 文件/目录侧：先收集，再统一处理 ----
$labeled = New-Object System.Collections.ArrayList
foreach ($root in $Path) {
  if (-not (Test-Path -LiteralPath $root)) { Write-Host "跳过（不存在）：$root"; continue }
  $root = (Resolve-Path -LiteralPath $root).ProviderPath

  # 目录树可能很大：只关心带显式标签的项
  $items = @((Get-Item -LiteralPath $root -Force))
  if ((Get-Item -LiteralPath $root -Force).PSIsContainer) {
    $items += @(Get-ChildItem -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue)
  }
  foreach ($it in $items) {
    try { $label = [O2aIntegrity]::GetLabel($it.FullName) } catch { continue }
    if ($label) { [void]$labeled.Add([pscustomobject]@{ Path = $it.FullName; SID = $label }) }
  }
}

if ($labeled.Count -eq 0) {
  Write-Host '未发现任何显式完整性标签 —— 该问题在本机当前不存在。'
  exit 0
}

Write-Host ''
Write-Host ("发现 {0} 个带显式完整性标签的项：" -f $labeled.Count)
$labeled | Group-Object SID | ForEach-Object {
  Write-Host ("  {0} ({1}) × {2}" -f (Get-IntegrityName $_.Name), $_.Name, $_.Count)
}
$labeled | Select-Object -First 10 | ForEach-Object { Write-Host ("    " + $_.Path) }
if ($labeled.Count -gt 10) { Write-Host ("    …… 另 {0} 项" -f ($labeled.Count - 10)) }

if ($Report) {
  Write-Host ''
  Write-Host '（-Report 模式，未做任何修改。去掉 -Report 即执行清除。）'
  exit 0
}

Write-Host ''
Write-Host '清除中……'
$failed = @()
foreach ($row in $labeled) {
  $rc = [O2aIntegrity]::ClearLabel($row.Path)
  if ($rc -ne 0) { $failed += ("{0}（Win32 错误 {1}：{2}）" -f $row.Path, $rc, (New-Object System.ComponentModel.Win32Exception($rc)).Message) }
}

Write-Host ''
Write-Host ("== 结果：清除 {0} 个，失败 {1} 个 ==" -f ($labeled.Count - $failed.Count), $failed.Count)
if ($failed.Count -gt 0) {
  $failed | Select-Object -First 10 | ForEach-Object { Write-Host ("  ! " + $_) }
  exit 1
}
Write-Host ''
Write-Host '完成。请关闭正在运行的 o2a-desktop / o2a-engine，然后重新启动程序。'
Write-Host '启动后可在 o2a-desktop.log 里看到「托盘图标已注册到通知区域: …」以确认生效。'
exit 0
