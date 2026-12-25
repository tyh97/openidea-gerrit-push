#requires -Version 7.0
<#
.SYNOPSIS
  Build openidea-gerrit-push into dist/tyh97.gerrit-push-<version>.oiplugin.
  Only builds and packages. It never changes the version and never commits:
  bump the version in plugin.toml + Cargo.toml and run git yourself when you
  want to release.
.EXAMPLE
  pwsh scripts/release.ps1
#>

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

# 别把本机 Cargo 注册表路径（C:\Users\<用户名>\.cargo）与用户目录（rustup 工具链的
# 标准库源码路径等）写进 wasm：构建机用户名会随发布包泄露（与 publish.ps1 保持一致）
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$env:RUSTFLAGS = "--remap-path-prefix=$cargoHome=cargo --remap-path-prefix=$env:USERPROFILE=user"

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
foreach ($name in @('plugin.toml', 'icon.svg', 'README.md', 'README.en.md', 'LICENSE', 'settings.schema.json')) {
    $entries.Add([pscustomobject]@{ Source = (Join-Path $root $name); Name = $name })
}
$entries.Add([pscustomobject]@{ Source = (Join-Path $root 'dist/plugin.wasm'); Name = 'dist/plugin.wasm' })
Get-ChildItem (Join-Path $root 'web') -File | Sort-Object Name | ForEach-Object {
    $entries.Add([pscustomobject]@{ Source = $_.FullName; Name = "web/$($_.Name)" })
}
# 清单与设置页文案的中英文译文：IDE 按界面语言读取 locales/<tag>.json
$locales = Join-Path $root 'locales'
if (Test-Path $locales) {
    Get-ChildItem $locales -File | Sort-Object Name | ForEach-Object {
        $entries.Add([pscustomobject]@{ Source = $_.FullName; Name = "locales/$($_.Name)" })
    }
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

Write-Host ""
Write-Host "打包完成（v$version）。本脚本不改版本号、不自动提交；发布节奏自行掌握："
Write-Host "  · 升版本：同步修改 plugin.toml 与 Cargo.toml 的 version 后重跑本脚本；"
Write-Host "  · 提交：需要时自行 git add / git commit。"
