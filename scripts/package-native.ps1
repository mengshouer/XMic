[CmdletBinding()]
param(
  [string]$ReleaseNotesFile = ''
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

. (Join-Path $PSScriptRoot 'native-hash.ps1')

$root = Split-Path $PSScriptRoot -Parent
$manifest = Get-Content (Join-Path $root 'Cargo.toml') -Raw
if ($manifest -notmatch '(?ms)\[workspace\.package\].*?^version\s*=\s*"(\d+\.\d+\.\d+)"') { throw 'Missing workspace version' }
$version = $Matches[1]
$exe = Join-Path $root 'target/release/XMic.exe'
$inputs = Get-Content (Join-Path $root 'artifacts/licenses/release-inputs.json') -Raw -Encoding utf8 | ConvertFrom-Json
$lockHash = (Get-NativeSha256 (Join-Path $root 'Cargo.lock'))
if ($inputs.version -ne $version -or $inputs.cargoLockSha256 -ne $lockHash) { throw 'License inputs are stale' }
if ($inputs.cargoNoticesSha256 -ne (Get-NativeSha256 (Join-Path $root 'artifacts/licenses/CARGO_THIRD_PARTY_NOTICES.txt'))) {throw 'Cargo notice content is stale'}
if (-not (Test-Path $exe)) { throw "Missing executable: $exe" }
$info=[Diagnostics.FileVersionInfo]::GetVersionInfo($exe)
if ($info.ProductVersion -ne $version -or $info.FileDescription -ne 'XMic native microphone processor') {throw 'Executable does not match the native release version'}
$makensis = $env:XMIC_MAKENSIS
if (-not $makensis) {
  $command = Get-Command makensis.exe -ErrorAction SilentlyContinue
  if ($command) { $makensis = $command.Source }
}
if (-not $makensis) {
  foreach ($programFiles in @(${env:ProgramFiles(x86)}, $env:ProgramFiles)) {
    if (-not $programFiles) { continue }
    $candidate = Join-Path $programFiles 'NSIS/makensis.exe'
    if (Test-Path -LiteralPath $candidate -PathType Leaf) {
      $makensis = $candidate
      break
    }
  }
}
if (-not $makensis -or -not (Test-Path -LiteralPath $makensis -PathType Leaf)) { throw 'Install NSIS or set XMIC_MAKENSIS to the full path of makensis.exe' }
$release = Join-Path $root 'artifacts/release'
$installerDir = Join-Path $root 'target/release/bundle/nsis'
New-Item -ItemType Directory -Force $installerDir | Out-Null
$installer = Join-Path $installerDir "XMic_${version}_x64-setup.exe"
& $makensis "/DVERSION=$version" "/DAPP_EXE=$exe" "/DOUTFILE=$installer" (Join-Path $root 'installer/xmic.nsi')
if ($LASTEXITCODE -ne 0) { throw 'NSIS compilation failed' }
if (Test-Path $release) { Remove-Item $release -Recurse -Force }
New-Item -ItemType Directory $release | Out-Null
Copy-Item $exe (Join-Path $release 'XMic.exe')
Copy-Item $installer $release
$stage = Join-Path $root 'artifacts/native-package-staging'
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
$portable = Join-Path $stage 'XMic_x64-portable'
New-Item -ItemType Directory -Force (Join-Path $portable 'data') | Out-Null
Copy-Item $exe (Join-Path $portable 'XMic.exe')
[IO.File]::WriteAllBytes((Join-Path $portable 'portable.flag'), [byte[]]@())
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$portableZip=Join-Path $release 'XMic_x64-portable.zip'
$archive=[IO.Compression.ZipFile]::Open($portableZip,[IO.Compression.ZipArchiveMode]::Create)
try {
  $null=$archive.CreateEntry('XMic_x64-portable/')
  $null=[IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive,$exe,'XMic_x64-portable/XMic.exe',[IO.Compression.CompressionLevel]::Optimal)
  $null=$archive.CreateEntry('XMic_x64-portable/portable.flag')
  $null=$archive.CreateEntry('XMic_x64-portable/data/')
} finally {$archive.Dispose()}
$payloads = @("XMic_${version}_x64-setup.exe", 'XMic.exe', 'XMic_x64-portable.zip')
if (@($inputs.mplPackages).Count -gt 0) {
  $sourceStage = Join-Path $stage 'mpl'
  New-Item -ItemType Directory -Force (Join-Path $sourceStage 'sources') | Out-Null
  $lines = @('XMic MPL-2.0 Source Code', "Version: $version", "Cargo.lock SHA-256: $lockHash")
  foreach ($package in $inputs.mplPackages) {
    $destination = Join-Path $sourceStage "sources/$($package.name)-$($package.version)"
    $sourceFiles=@(Get-ChildItem -LiteralPath $package.root -Recurse -Force)
    if (@($sourceFiles | Where-Object {$_.Attributes -band [IO.FileAttributes]::ReparsePoint}).Count) {throw 'Source bundle cannot contain reparse points'}
    $regular=@($sourceFiles | Where-Object {-not $_.PSIsContainer})
    if ($regular.Count -gt 1000 -or ($regular | Measure-Object Length -Sum).Sum -gt 20MB) {throw 'Source bundle exceeds policy bounds'}
    Copy-Item -LiteralPath $package.root -Destination $destination -Recurse
    $lines += "$($package.name) $($package.version)"
  }
  $lines | Set-Content (Join-Path $sourceStage 'MPL_SOURCE_CODE.txt') -Encoding utf8
  Copy-Item (Join-Path $root 'third-party/licenses/MPL-2.0.txt') (Join-Path $sourceStage 'LICENSE-MPL-2.0.txt')
  $name = "XMic_${version}_MPL-2.0-source.zip"
  [IO.Compression.ZipFile]::CreateFromDirectory($sourceStage,(Join-Path $release $name),[IO.Compression.CompressionLevel]::Optimal,$false)
  $payloads += $name
}
$releaseNotesPath = if ($ReleaseNotesFile) {
  $ReleaseNotesFile
} else {
  Join-Path $root 'docs/release-notes.md'
}
if (-not (Test-Path -LiteralPath $releaseNotesPath -PathType Leaf)) {
  throw "Release notes input is missing: $releaseNotesPath"
}
$releaseNotes = [IO.File]::ReadAllText((Convert-Path -LiteralPath $releaseNotesPath), [Text.Encoding]::UTF8)
if ([string]::IsNullOrWhiteSpace($releaseNotes)) {
  throw "Release notes input is empty: $releaseNotesPath"
}
$executableUrl = "https://github.com/mengshouer/XMic/releases/download/v$version/XMic.exe"
$executableHash = Get-NativeSha256 (Join-Path $release 'XMic.exe')
$executableSize = [UInt64](Get-Item (Join-Path $release 'XMic.exe')).Length
$updatePackages = foreach ($distribution in @('installer', 'standalone', 'portable')) {
  [ordered]@{
    distribution = $distribution
    url = $executableUrl
    sha256 = $executableHash
    size = $executableSize
  }
}
$update = [ordered]@{
  schemaVersion = 1
  version = $version
  channel = 'stable'
  publishedAt = [DateTime]::UtcNow.ToString('o')
  releaseNotes = $releaseNotes
  packages = $updatePackages
}
[IO.File]::WriteAllText(
  (Join-Path $release 'update.json'),
  ($update | ConvertTo-Json -Depth 5),
  [Text.UTF8Encoding]::new($false)
)
$releasePayloads = @($payloads + 'update.json')
$checksums = foreach ($name in $releasePayloads) {
  $file = Join-Path $release $name
  if ((Get-Item $file).Length -eq 0) { throw "Empty payload $name" }
  $hash = (Get-NativeSha256 $file)
  "$hash  $name"
}
[IO.File]::WriteAllText((Join-Path $release 'SHA256SUMS.txt'), ($checksums -join "`n") + "`n", [Text.UTF8Encoding]::new($false))
@{ version=$version; payloads=$releasePayloads } | ConvertTo-Json | Set-Content (Join-Path $root 'artifacts/release-manifest.json') -Encoding utf8
Remove-Item $stage -Recurse -Force
Write-Output "Prepared native release assets in $release"
