<#
.SYNOPSIS
  给 Windows 产物做 Authenticode 代码签名，消除「无法验证发布者 / 未知发布者」安全警告。

.DESCRIPTION
  双击未签名且带 Mark-of-the-Web 的 exe 时，Windows Attachment Manager 会弹出
  「打开文件 - 安全警告：无法验证发布者。你确定要运行此软件吗?」。根治办法是给产物签名：
    - 有正式代码签名证书（OV/EV）：只传 -Thumbprint，脚本直接用。
    - 没有：脚本自动创建自签名码签名证书，并把它装进当前用户的
      「受信任的根证书颁发机构」+「受信任的发布者」，本机双击即不再提示。

  脚本同时会清掉产物的 Zone.Identifier 备用数据流（MOTW），这是「发送方」字段的来源。

.PARAMETER Path
  要签名的 exe 路径，可传多个。缺省签当前仓库的三个已知产物位置（存在才签）。

.PARAMETER Thumbprint
  已有代码签名证书的指纹。不传则使用/创建自签名证书 CN=o2a-proxy Development。

.PARAMETER SubjectName
  自签名证书主体，默认 CN=o2a-proxy Development, O=o2a-proxy, C=CN。

.PARAMETER TimestampServer
  时间戳服务，默认 http://timestamp.digicert.com（签名过期后仍有效）。

.PARAMETER Force
  文件被占用（比如程序正在运行）时也继续尝试；默认报错退出。

.EXAMPLE
  pwsh -File desktop/scripts/sign-windows.ps1
  对默认产物列表签名。

.EXAMPLE
  pwsh -File desktop/scripts/sign-windows.ps1 -Thumbprint 009B7A1958795F3120EFA87E6C3A328D1E592FFD
  用已有的正式证书签名。

.NOTES
  自签名证书只在本机受信任。要把产物发给别人，需要：
    1) 购买正式代码签名证书；或
    2) 让对方先导入导出的 .cer（脚本会打印路径）到「受信任的发布者」。
  导出的证书/私钥已被 .gitignore 屏蔽（*.cer/*.pfx/*.p12/*.pvk），绝不可入库。
#>
[CmdletBinding()]
param(
  [string[]]$Path = @(),
  [string]$Thumbprint = '',
  [string]$SubjectName = 'CN=o2a-proxy Development, O=o2a-proxy, C=CN',
  [string]$TimestampServer = 'http://timestamp.digicert.com',
  [switch]$Force
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)   # desktop/scripts -> 仓库根

if ($Path.Count -eq 0) {
  $Path = @(
    (Join-Path $root 'o2a-desktop.exe'),
    (Join-Path $root 'o2a-engine.exe'),
    (Join-Path $root 'desktop/src-tauri/target/release/o2a-desktop.exe'),
    (Join-Path $root 'desktop/dist-portable/o2a-proxy/o2a-proxy.exe'),
    (Join-Path $root 'desktop/dist-portable/o2a-proxy/o2a-engine.exe')
  )
}

function Get-CodeSigningCert {
  if ($Thumbprint) {
    $c = Get-ChildItem Cert:\CurrentUser\My | Where-Object { $_.Thumbprint -eq $Thumbprint }
    if (-not $c) { throw "在 Cert:\CurrentUser\My 找不到指纹为 $Thumbprint 的证书" }
    if (-not $c.HasPrivateKey) { throw "证书 $Thumbprint 没有私钥，无法签名" }
    return $c
  }

  $existing = Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert |
    Where-Object { $_.Subject -eq $SubjectName -and $_.NotAfter -gt (Get-Date).AddDays(30) } |
    Sort-Object NotAfter -Descending | Select-Object -First 1
  if ($existing) {
    Write-Host "复用已有自签名证书：$($existing.Subject) [$($existing.Thumbprint)]"
    return $existing
  }

  Write-Host "创建自签名代码签名证书：$SubjectName（5 年有效）"
  $new = New-SelfSignedCertificate `
    -Type CodeSigningCert `
    -Subject $SubjectName `
    -CertStoreLocation 'Cert:\CurrentUser\My' `
    -KeyUsage DigitalSignature `
    -KeyAlgorithm RSA -KeyLength 3072 `
    -HashAlgorithm SHA256 `
    -NotAfter (Get-Date).AddYears(5) `
    -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
  return $new
}

function Install-Trust($cert) {
  # Import-Certificate 写 Root 会报 "UI is not allowed in this operation."，必须用 certutil。
  $cer = Join-Path ([System.IO.Path]::GetTempPath()) 'o2a-codesign.cer'
  Export-Certificate -Cert $cert -FilePath $cer -Force | Out-Null

  $stores = @('Root', 'TrustedPublisher')
  foreach ($store in $stores) {
    $already = Get-ChildItem "Cert:\CurrentUser\$store" | Where-Object { $_.Thumbprint -eq $cert.Thumbprint }
    if ($already) {
      Write-Host "  已受信任：CurrentUser\$store"
      continue
    }
    & certutil.exe -user -addstore -f $store $cer | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "certutil 导入 CurrentUser\$store 失败（exit $LASTEXITCODE）" }
    Write-Host "  已导入：CurrentUser\$store"
  }
  Write-Host "  导出证书（可发给他人安装）：$cer"
  return $cer
}

function Clear-Motw($file) {
  try {
    $streams = Get-Item -LiteralPath $file -Stream * -ErrorAction Stop | Where-Object { $_.Stream -eq 'Zone.Identifier' }
    if ($streams) {
      Remove-Item -LiteralPath $file -Stream 'Zone.Identifier' -ErrorAction Stop
      Write-Host "  已清除 MOTW（Zone.Identifier）"
    }
  } catch {
    Write-Host "  （未检测到 MOTW，跳过）"
  }
}

# ---- 主体 ----
$cert = Get-CodeSigningCert
if (-not $Thumbprint) {
  Install-Trust $cert | Out-Null
} else {
  Write-Host "使用指定证书：$($cert.Subject) [$($cert.Thumbprint)]"
}

$signed = 0
$skipped = 0
$notFound = 0
$failed = @()

foreach ($file in $Path) {
  if (-not (Test-Path -LiteralPath $file)) {
    Write-Host "跳过（不存在）：$file"
    $notFound++
    continue
  }

  Write-Host "签名：$file"
  $cur = Get-AuthenticodeSignature -LiteralPath $file
  if ($cur.Status -eq 'Valid' -and $cur.SignerCertificate -and $cur.SignerCertificate.Thumbprint -eq $cert.Thumbprint) {
    Write-Host "  已是本证书的有效签名，跳过（重签会重置时间戳）"
    Clear-Motw $file
    $skipped++
    continue
  }

  $locked = $false
  try {
    # 提前探测占用，给用户可读的报错而不是 Set-AuthenticodeSignature 的原始异常
    $fs = [System.IO.File]::Open($file, 'Open', 'ReadWrite', 'None')
    $fs.Close()
  } catch {
    $locked = $true
    if (-not $Force) {
      $failed += "$file（文件被占用：请先退出正在运行的程序，或加 -Force 用热替换方式签名）"
      Write-Error "文件被占用，无法签名：$file" -ErrorAction Continue
      continue
    }
  }

  if ($locked) {
    # 程序正在运行：Windows 只允许「重命名」正在执行的 exe，不允许写入。
    # 于是签同一目录下的临时副本（同卷才能 rename 替换），签完改名换上去，
    # 旧文件改名为 *.exe.locked，退出程序后才能删。
    Write-Host '  文件被占用，改用副本签名 + 重命名替换'
    $tmp = Join-Path (Split-Path -Parent $file) ("_sig_" + [System.IO.Path]::GetFileName($file))
    $swapped = $false
    try {
      Copy-Item -LiteralPath $file -Destination $tmp -Force
      Set-AuthenticodeSignature -FilePath $tmp -Certificate $cert `
        -HashAlgorithm SHA256 -TimestampServer $TimestampServer | Out-Null
      $checkTmp = Get-AuthenticodeSignature -FilePath $tmp
      if ($checkTmp.Status -ne 'Valid') { throw "副本签名状态 $($checkTmp.Status)：$($checkTmp.StatusMessage)" }
      $old = "$file.locked"
      if (Test-Path -LiteralPath $old) { Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue }
      Rename-Item -LiteralPath $file -NewName ([System.IO.Path]::GetFileName($old)) -ErrorAction Stop
      Copy-Item -LiteralPath $tmp -Destination $file -Force -ErrorAction Stop
      Clear-Motw $file
      $swapped = $true
      Write-Host "  OK  Status=Valid  Signer=$($checkTmp.SignerCertificate.Subject)（旧文件：$old，退出程序后可删）"
      $signed++
    } catch {
      $failed += "$file（热替换签名失败：$($_.Exception.Message)）"
    } finally {
      Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
    }
    if ($swapped) { continue }
    continue
  }

  try {
    $sig = Set-AuthenticodeSignature -FilePath $file -Certificate $cert `
      -HashAlgorithm SHA256 -TimestampServer $TimestampServer
    Clear-Motw $file
    $check = Get-AuthenticodeSignature -FilePath $file
    if ($check.Status -eq 'Valid') {
      Write-Host "  OK  Status=$($check.Status)  Signer=$($check.SignerCertificate.Subject)"
      $signed++
    } else {
      $failed += "$file（签名状态 $($check.Status)：$($check.StatusMessage)）"
    }
  } catch {
    $failed += "$file（$($_.Exception.Message)）"
  }
}

Write-Host ''
Write-Host "== 结果：签名 $signed，已是本证书签名 $skipped，不存在 $notFound，失败 $($failed.Count) =="
if ($failed.Count -gt 0) {
  $failed | ForEach-Object { Write-Host "  ! $_" }
  exit 1
}
exit 0
