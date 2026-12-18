#requires -Version 7.0
<#
.SYNOPSIS
  Build openidea-gerrit-push into dist/tyh97.gerrit-push-<version>.oiplugin.
  When the manifest version changed since the last commit, the new version is
  committed automatically as `release: v<version>`.
.EXAMPLE
  pwsh scripts/release.ps1
  pwsh scripts/release.ps1 -ForceCommit
#>
param([switch]$ForceCommit)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$manifest = Get-Content plugin.toml -Raw -Encoding UTF8
if ($manifest -notmatch '(?m)^version\s*=\s*"([^"]+)"') { throw 'plugin.toml 中找不到 version' }
$version = $Matches[1]
$cargo = Get-Content Cargo.toml -Raw -Encoding UTF8
if ($cargo -notmatch '(?m)^version\s*=\s*"([^"]+)"') { throw 'Cargo.toml 中找不到 version' }
if ($Matches[1] -ne $version) {
    throw "版本不一致：plugin.toml=$version，Cargo.toml=$($Matches[1])；请先把两处改成同一版本"
}
Write-Host "Building openidea-gerrit-push v$version ..."

# 别把本机 Cargo 注册表路径（C:\Users\<用户名>\.cargo）写进 wasm
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$env:RUSTFLAGS = "--remap-path-prefix=$cargoHome=cargo"

cargo build --release --target wasm32-wasip2
if ($LASTEXITCODE -ne 0) { throw "cargo build 失败（exit $LASTEXITCODE）" }
$wasm = Join-Path $root 'target/wasm32-wasip2/release/openidea_gerrit_push.wasm'
if (-not (Test-Path $wasm)) { throw "找不到构建产物 $wasm" }

New-Item -ItemType Directory -Force (Join-Path $root 'dist') | Out-Null
Copy-Item $wasm (Join-Path $root 'dist/plugin.wasm') -Force

$pkg = Join-Path $root "dist/tyh97.gerrit-push-$version.oiplugin"
if (Test-Path -LiteralPath $pkg) { [System.IO.File]::Delete($pkg) }
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$entries = [System.Collections.Generic.List[object]]::new()
foreach ($name in @('plugin.toml', 'icon.svg', 'README.md', 'LICENSE')) {
    $entries.Add([pscustomobject]@{ Source = (Join-Path $root $name); Name = $name })
}
$entries.Add([pscustomobject]@{ Source = (Join-Path $root 'dist/plugin.wasm'); Name = 'dist/plugin.wasm' })
Get-ChildItem (Join-Path $root 'web') -File | Sort-Object Name | ForEach-Object {
    $entries.Add([pscustomobject]@{ Source = $_.FullName; Name = "web/$($_.Name)" })
}
# README 里引用了 docs/*.png，截图必须随包一起发布，否则包内 README 图裂
$docs = Join-Path $root 'docs'
if (Test-Path $docs) {
    Get-ChildItem $docs -File | Sort-Object Name | ForEach-Object {
        $entries.Add([pscustomobject]@{ Source = $_.FullName; Name = "docs/$($_.Name)" })
    }
}
$archive = [System.IO.Compression.ZipFile]::Open($pkg, [System.IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($entry in $entries) {
        [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
            $archive, $entry.Source, $entry.Name, [System.IO.Compression.CompressionLevel]::Optimal
        ) | Out-Null
    }
} finally {
    $archive.Dispose()
}
$pkgInfo = Get-Item $pkg
Write-Host "Package: dist/tyh97.gerrit-push-$version.oiplugin ($([math]::Round($pkgInfo.Length / 1KB, 1)) KB)"
Write-Host "Wasm:    dist/plugin.wasm ($([math]::Round((Get-Item (Join-Path $root 'dist/plugin.wasm') | Select-Object -ExpandProperty Length) / 1KB, 1)) KB)"

# Auto-commit when the version changed since HEAD (or -ForceCommit).
$headVersion = $null
git rev-parse --verify HEAD *> $null
if ($LASTEXITCODE -eq 0) {
    $previous = (git show HEAD:plugin.toml 2>$null) -join "`n"
    if ($previous -match '(?m)^version\s*=\s*"([^"]+)"') { $headVersion = $Matches[1] }
}
$versionChanged = ($null -eq $headVersion) -or ($headVersion -ne $version)
$changes = @(git status --porcelain)
if ($changes.Count -gt 0) {
    if ($versionChanged -or $ForceCommit) {
        git add -A
        if ($LASTEXITCODE -ne 0) { throw 'git add 失败' }
        git commit -m "release: v$version"
        if ($LASTEXITCODE -ne 0) { throw 'git commit 失败' }
        Write-Host "Auto-committed: release: v$version"
    } else {
        Write-Host "版本未变化（仍为 $version），改动未自动提交；需要时加 -ForceCommit。"
    }
} else {
    Write-Host "工作区干净，无需提交（v$version）。"
}
