[CmdletBinding()]
param([switch]$SkipUi)
$ErrorActionPreference='Stop'
Set-StrictMode -Version Latest

. (Join-Path $PSScriptRoot 'native-hash.ps1')

$root=Split-Path $PSScriptRoot -Parent
$release=Join-Path $root 'artifacts/release'
$manifest=Get-Content (Join-Path $root 'artifacts/release-manifest.json') -Raw -Encoding utf8 | ConvertFrom-Json
$expected=@(@($manifest.payloads)+'SHA256SUMS.txt' | Sort-Object)
$actual=@(Get-ChildItem $release -File | ForEach-Object Name | Sort-Object)
if (Compare-Object $expected $actual) {throw 'Release payload set mismatch'}
$lines=@(Get-Content (Join-Path $release 'SHA256SUMS.txt'))
if ($lines.Count -ne @($manifest.payloads).Count) {throw 'Checksum entry count mismatch'}
foreach ($name in $manifest.payloads) {
 $hash=(Get-NativeSha256 (Join-Path $release $name))
 if (@($lines | Where-Object {$_ -ceq "$hash  $name"}).Count -ne 1) {throw "Checksum mismatch: $name"}
}
$updatePath=Join-Path $release 'update.json'
$update=Get-Content $updatePath -Raw -Encoding utf8 | ConvertFrom-Json
if ([int]$update.schemaVersion -ne 1) {throw 'Unsupported update manifest schema'}
if ([string]$update.version -ne [string]$manifest.version) {throw 'Update manifest version mismatch'}
if ([string]$update.channel -ne 'stable') {throw 'Update manifest channel must be stable'}
if ([string]::IsNullOrWhiteSpace([string]$update.publishedAt)) {throw 'Update manifest publishedAt is empty'}
if ($update.releaseNotes -isnot [string] -or [string]::IsNullOrWhiteSpace($update.releaseNotes)) {throw 'Update manifest releaseNotes must be a nonempty string'}
$packages=@($update.packages)
if ($packages.Count -ne 3) {throw 'Update manifest must contain installer, standalone and portable packages'}
$distributions=@($packages | ForEach-Object {[string]$_.distribution})
if (@('installer','standalone','portable' | Where-Object {$_ -notin $distributions}).Count -or $distributions.Count -ne @($distributions | Sort-Object -Unique).Count) {throw 'Update manifest package identities are incomplete or duplicated'}
$standalone=$packages | Where-Object {$_.distribution -eq 'standalone'} | Select-Object -First 1
foreach ($package in $packages) {
 try {$uri=[Uri]$package.url} catch {throw "Invalid update package URL: $($package.distribution)"}
 if ($uri.Scheme -ne 'https' -or [string]::IsNullOrWhiteSpace($uri.Host)) {throw "Update package URL is not HTTPS: $($package.distribution)"}
 $name=[IO.Path]::GetFileName($uri.AbsolutePath)
 if ([string]::IsNullOrWhiteSpace($name) -or $name -notin @($manifest.payloads)) {throw "Update package does not reference a release payload: $($package.distribution)"}
 $file=Join-Path $release $name
 $actualSize=[UInt64](Get-Item $file).Length
 $actualHash=Get-NativeSha256 $file
 if ([UInt64]$package.size -ne $actualSize -or [string]$package.sha256 -cne $actualHash) {throw "Update package metadata mismatch: $($package.distribution)"}
 if ([string]$package.url -cne [string]$standalone.url -or [UInt64]$package.size -ne [UInt64]$standalone.size -or [string]$package.sha256 -cne [string]$standalone.sha256) {throw 'Distribution packages must all identify the same XMic executable'}
}
if ([IO.Path]::GetFileName(([Uri]$standalone.url).AbsolutePath) -cne 'XMic.exe') {throw 'Update packages must reference XMic.exe'}
$exeBytes=[IO.File]::ReadAllBytes((Join-Path $release 'XMic.exe'))
$resourceText=[Text.Encoding]::Unicode.GetString($exeBytes)
if ($resourceText -notmatch 'XMicUpdateProtocol\0+2\0') {throw 'XMicUpdateProtocol 2 is missing from XMic.exe'}
$binaryText=[Text.Encoding]::UTF8.GetString($exeBytes)

foreach ($notice in @('LICENSE','THIRD_PARTY_NOTICES.md','artifacts/licenses/CARGO_THIRD_PARTY_NOTICES.txt','artifacts/webrtc/win-x64/WEBRTC_THIRD_PARTY_NOTICES.txt','third-party/licenses/lucide-ISC.txt')) {
 $text=[IO.File]::ReadAllText((Join-Path $root $notice),[Text.Encoding]::UTF8)
 if (-not $binaryText.Contains($text)) {throw "A required notice was not embedded: $notice"}
}
$binaryText=$null
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip=[IO.Compression.ZipFile]::OpenRead((Join-Path $release 'XMic_x64-portable.zip'))
try {
 $files=@($zip.Entries | ForEach-Object FullName)
 $required=@('XMic_x64-portable/XMic.exe','XMic_x64-portable/portable.flag')
 foreach ($name in $required) {if ($name -notin $files){throw "Missing portable ZIP entry: $name"}}
 if (@($files | Where-Object {$_ -notmatch '^XMic_x64-portable/(XMic\.exe|portable\.flag|data/)?$'}).Count) {throw 'Unexpected portable ZIP content'}
} finally {$zip.Dispose()}
$scratch=Join-Path ([IO.Path]::GetTempPath()) ('xmic-native-release-'+[Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $scratch | Out-Null
function Invoke-Probe([string]$Directory,[string]$Mode) {
 $report=Join-Path $Directory 'self-test.json'
 $start=[Diagnostics.ProcessStartInfo]::new()
 $start.FileName=Join-Path $Directory 'XMic.exe'
 $start.Arguments='--runtime-self-test "'+$report+'"'
 $start.WorkingDirectory=$Directory
 $start.UseShellExecute=$false
 $start.EnvironmentVariables['APPDATA']=Join-Path $scratch 'roaming'
 $start.EnvironmentVariables['LOCALAPPDATA']=Join-Path $scratch 'local'
 $process=[Diagnostics.Process]::Start($start)
 if (-not $process.WaitForExit(45000)) {$process.Kill();throw "Runtime probe timed out: $Mode"}
 if ($process.ExitCode -ne 0) {throw "Runtime probe failed: $Mode ($($process.ExitCode))"}
 $result=Get-Content $report -Raw -Encoding utf8 | ConvertFrom-Json
 if ($result.diagnostics.mode -ne $Mode -or -not $result.embeddedLibraryMatches -or -not $result.currentRuntimeCleaned -or -not $result.diagnostics.dspSelectionPinned) {throw "Runtime invariant failed: $Mode"}
 if ($result.diagnostics.actualDspAbi -ne $result.diagnostics.expectedDspAbi) {throw 'DSP ABI mismatch'}
 if ($result.diagnostics.PSObject.Properties.Name -contains 'webviewDataDirectory') {throw 'WebView diagnostics survived native migration'}
}
try {
 $standard=Join-Path $scratch 'standard';New-Item -ItemType Directory $standard | Out-Null
 Copy-Item (Join-Path $release 'XMic.exe') $standard
 Invoke-Probe $standard 'standard'
 [IO.Compression.ZipFile]::ExtractToDirectory((Join-Path $release 'XMic_x64-portable.zip'),(Join-Path $scratch 'portable'))
 Invoke-Probe (Join-Path $scratch 'portable/XMic_x64-portable') 'portable'
 if (-not $SkipUi) {
  $report=Join-Path $scratch 'ui.json'
  $p=Start-Process (Join-Path $release 'XMic.exe') -ArgumentList @('--ui-self-test', ('"{0}"' -f $report)) -PassThru
  if (-not $p.WaitForExit(20000)) {$p.Kill();throw 'Native UI probe timed out'}
  if ($p.ExitCode -ne 0 -or -not (Test-Path $report)) {throw 'Native UI probe failed'}
  $ui=Get-Content $report -Raw -Encoding utf8 | ConvertFrom-Json
  if (-not $ui.nativeUi -or -not $ui.completed) {throw 'Native UI probe did not complete'}
 }
 Write-Output 'Native release payloads, checksums and runtime probes passed'
} finally {Remove-Item $scratch -Recurse -Force -ErrorAction SilentlyContinue}
