$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
Set-Location $root
$version = $env:VER
if ($version -notmatch '^\d+\.\d+\.\d+$') { throw 'Invalid MSI version' }
$wix = Join-Path ${env:ProgramFiles(x86)} 'WiX Toolset v3.14/bin'
if ($env:WIX) { $wix = Join-Path $env:WIX 'bin' }
$exe = (Resolve-Path 'poc/gpui/target/dist/my-gui.exe').Path
$actual = & $exe --version
if ($LASTEXITCODE -ne 0 -or $actual -ne "my-gui $version") { throw "Unexpected version: $actual" }
New-Item -ItemType Directory -Path dist -Force | Out-Null
$pkg = "my-gui-v$version-windows-x64.msi"
$object = Join-Path $env:RUNNER_TEMP 'my-gui.wixobj'
& (Join-Path $wix 'candle.exe') -nologo -arch x64 "-dVersion=$version" "-dExecutable=$exe" "-dRoot=$root" -out $object tools/windows/installer.wxs
if ($LASTEXITCODE -ne 0) { throw 'candle failed' }
& (Join-Path $wix 'light.exe') -nologo -spdb -out "dist/$pkg" $object
if ($LASTEXITCODE -ne 0) { throw 'light failed' }
$installer = (Resolve-Path "dist/$pkg").Path
$installed = Join-Path $env:ProgramFiles 'my-gui/my-gui.exe'
$run = Start-Process msiexec.exe -ArgumentList "/i `"$installer`" /qn /norestart" -Wait -PassThru
if ($run.ExitCode -ne 0) { throw "MSI install failed: $($run.ExitCode)" }
try {
    $smoke = & $installed --version
    if ($LASTEXITCODE -ne 0 -or $smoke -ne $actual) { throw "Installed binary failed: $smoke" }
} finally {
    $run = Start-Process msiexec.exe -ArgumentList "/x `"$installer`" /qn /norestart" -Wait -PassThru
    if ($run.ExitCode -ne 0 -or (Test-Path $installed)) { throw 'MSI uninstall failed' }
}
$hash = (Get-FileHash -Algorithm SHA256 $installer).Hash.ToLowerInvariant()
Set-Content -Encoding ascii -Path "dist/$pkg.sha256" -Value "$hash  $pkg" -NoNewline
