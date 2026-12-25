[CmdletBinding()]
param(
    [string]$RepoPath=(Get-Location).Path,
    [string]$ScratchPath='D:\daozai-build\tmp\native-usb-submission-previews',
    [string]$OutputDirectory=(Join-Path $PSScriptRoot 'screenshots'),
    [string]$CargoTargetDirectory
)
$ErrorActionPreference='Stop'
$sourceCommit='c26376435dbcf3dfb407520cd697b928d34e2374'
$RepoPath=[IO.Path]::GetFullPath($RepoPath)
$ScratchPath=[IO.Path]::GetFullPath($ScratchPath)
$OutputDirectory=[IO.Path]::GetFullPath($OutputDirectory)
if (Test-Path -LiteralPath $ScratchPath) { throw 'ScratchPath must not already exist.' }
if ($ScratchPath -eq [IO.Path]::GetPathRoot($ScratchPath)) { throw 'ScratchPath cannot be a drive root.' }
$registeredPath=$ScratchPath
$evidencePath=$ScratchPath+'-evidence'
if (-not $CargoTargetDirectory) { $CargoTargetDirectory=$ScratchPath+'-cargo-target' }
$CargoTargetDirectory=[IO.Path]::GetFullPath($CargoTargetDirectory)
& git -C $RepoPath cat-file -e ($sourceCommit+'^{commit}')
if ($LASTEXITCODE) { throw 'Source commit unavailable in repository.' }
$envKeys=@('CARGO_BUILD_JOBS','CARGO_TARGET_DIR','TEMP','TMP','DAOZAI_DATA_DIR','DAOZAI_SUBMISSION_PREVIEW_DIR')
$savedEnv=@{}
foreach ($key in $envKeys) { $savedEnv[$key]=[Environment]::GetEnvironmentVariable($key,'Process') }
$registered=$false
try {
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $ScratchPath),$OutputDirectory,$evidencePath | Out-Null
    & git -C $RepoPath worktree add --detach $ScratchPath $sourceCommit
    if ($LASTEXITCODE) { throw 'Cannot create temporary worktree.' }
    $registered=$true
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'native-usb-submission-previews.rs') -Destination (Join-Path $ScratchPath 'src/native_usb_submission_previews.rs')
    Add-Content -LiteralPath (Join-Path $ScratchPath 'src/bluetooth_ui_tests.rs') -Value @'

#[cfg(all(windows,feature="sdk-js"))]
#[path="native_usb_submission_previews.rs"]
mod submission_previews;
'@
    Add-Content -LiteralPath (Join-Path $ScratchPath 'spike/wireless_match.rs') -Value @'

#[cfg(test)]
impl LocalPlugins {
    pub(crate) fn submission_seed_match(&mut self, rows: Vec<Candidate>) {
        self.smart_match=Session {
            start:Some(Instant::now()-Duration::from_secs(1)),
            rows,
            ..Default::default()
        };
    }
}
'@
    $runtime=Join-Path $ScratchPath '.screenshot-runtime'
    New-Item -ItemType Directory -Force -Path $runtime | Out-Null
    $env:CARGO_BUILD_JOBS='1'
    $env:CARGO_TARGET_DIR=$CargoTargetDirectory
    $env:TEMP=$runtime
    $env:TMP=$runtime
    $env:DAOZAI_DATA_DIR=Join-Path $runtime 'isolated-data'
    $env:DAOZAI_SUBMISSION_PREVIEW_DIR=$OutputDirectory
    Push-Location $ScratchPath
    try {
        & cargo +stable test --locked --lib --features record,sdk-js,sdk-material --target x86_64-pc-windows-msvc export_native_usb_submission_screenshots -- --ignored --test-threads=1 --nocapture *> (Join-Path $evidencePath 'screenshot-export.log')
        if ($LASTEXITCODE) { throw ('Screenshot export failed. See '+$evidencePath) }
        & cargo +stable test --locked --lib --features record,sdk-js,sdk-material --target x86_64-pc-windows-msvc smart_match -- --test-threads=1 *> (Join-Path $evidencePath 'matching-regressions.log')
        if ($LASTEXITCODE) { throw ('Matching regressions failed. See '+$evidencePath) }
    } finally { Pop-Location }
    $expected=@('01-device-list.png','02-hecate-detail.png','03-rainy75-wireless-detail.png','04-rainy75-wired-detail.png','05-wireless-resident.png','06-matching-mixed.png','07-matching-wired-only.png')
    foreach ($name in $expected) {
        if (-not (Test-Path -LiteralPath (Join-Path $OutputDirectory $name))) { throw ('Missing screenshot: '+$name) }
    }
    Write-Output ('Generated seven synthetic UI screenshots in '+$OutputDirectory)
} finally {
    foreach ($key in $envKeys) { [Environment]::SetEnvironmentVariable($key,$savedEnv[$key],'Process') }
    if ($registered) {
        $resolved=(Resolve-Path -LiteralPath $ScratchPath).ProviderPath
        if ([IO.Path]::GetFullPath($resolved) -ne $registeredPath) { throw 'Refusing cleanup: resolved worktree path changed.' }
        $head=(& git -C $ScratchPath rev-parse HEAD)
        if ($head -ne $sourceCommit) { throw 'Refusing cleanup: temporary worktree HEAD changed.' }
        & git -C $RepoPath worktree remove --force -- $ScratchPath
        if ($LASTEXITCODE) { throw 'Temporary worktree cleanup failed.' }
    }
}
