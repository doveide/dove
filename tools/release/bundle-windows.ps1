# Build dove.exe for x64 Windows and pack it into target\windows:
#   dove-<version>-x64-setup.exe   the installer (Inno Setup, windows\dove.iss)
#   dove-<version>-x64.zip         dove.exe alone, to copy anywhere
#   dove-<version>-x64.pdb.zip     dove.pdb, for symbolizing crash logs and dumps
#
# Needs Inno Setup 6.3 or newer (winget install JRSoftware.InnoSetup). To repackage an
# existing build without rebuilding, pass -Binary path\to\dove.exe; its dove.pdb must be
# beside it.
#
# Signing:
#   WINDOWS_SIGNING_DLIB unset  unsigned (SmartScreen warns whoever runs the setup)
#   WINDOWS_SIGNING_DLIB set    Azure Trusted Signing of dove.exe, the uninstaller and the
#                               setup: the path of the x64 Azure.CodeSigning.Dlib.dll. Needs
#                               WINDOWS_SIGNING_METADATA (the metadata.json naming the
#                               account and certificate profile; windows\signing-client.ps1
#                               fetches both) and an Azure identity to sign in with
#                               (AZURE_TENANT_ID, AZURE_CLIENT_ID and AZURE_CLIENT_SECRET).
param([string]$Binary)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# Run a program; a failure ends the script.
function Invoke-Tool([string]$Tool, [string[]]$Arguments) {
    & $Tool @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Tool failed ($LASTEXITCODE)" }
}

function Find-Iscc {
    $onPath = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($onPath) { return $onPath.Source }
    foreach ($root in ${env:ProgramFiles(x86)}, $env:ProgramFiles, "$env:LOCALAPPDATA\Programs") {
        $iscc = Join-Path $root 'Inno Setup 6\ISCC.exe'
        if (Test-Path $iscc) { return $iscc }
    }
    throw 'Inno Setup 6 is not installed: winget install JRSoftware.InnoSetup'
}

# The newest x64 signtool.exe of the installed Windows SDKs.
function Find-SignTool {
    $found = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\signtool.exe" -ErrorAction SilentlyContinue |
        Sort-Object { [version]$_.Directory.Parent.Name } |
        Select-Object -Last 1
    if (-not $found) { throw 'signtool.exe not found: install the Windows SDK' }
    $found.FullName
}

if ($Binary) { $Binary = (Resolve-Path -LiteralPath $Binary).Path }
Set-Location (Join-Path $PSScriptRoot '..\..')

if ((rustc -vV | Select-String '^host: ').Line -ne 'host: x86_64-pc-windows-msvc') {
    throw 'bundle-windows.ps1 builds on x64 Windows with the MSVC toolchain'
}

$dlib = $env:WINDOWS_SIGNING_DLIB
$metadata = $env:WINDOWS_SIGNING_METADATA
if ($dlib) {
    if (-not $metadata) { throw 'WINDOWS_SIGNING_DLIB is set but WINDOWS_SIGNING_METADATA is not' }
    foreach ($file in $dlib, $metadata) {
        if (-not (Test-Path -LiteralPath $file)) { throw "$file does not exist" }
    }
}
$iscc = Find-Iscc

$pkgid = cargo pkgid --locked -p dove
if ($LASTEXITCODE -ne 0) { throw 'cargo pkgid failed' }
$version = $pkgid -replace '^.*[#@]', ''
$name = "dove-$version-x64"

if (-not $Binary) {
    Write-Host "Building dove $version"
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
    # whisper.cpp for any x64 CPU rather than this machine's (#59).
    $env:GGML_NATIVE = 'OFF'
    # Every package, dev-dependencies too: build.rs lists them for Settings > About
    # Dove > Licenses with cargo metadata --offline, and a release build fails without.
    Invoke-Tool cargo @('fetch', '--locked')
    Invoke-Tool cargo @('build', '--release', '--locked', '-p', 'dove', '--target-dir', $target)
    $Binary = (Resolve-Path (Join-Path $target 'release\dove.exe')).Path
}
$pdb = [IO.Path]::ChangeExtension($Binary, 'pdb')
if (-not (Test-Path -LiteralPath $pdb)) {
    throw "No dove.pdb beside $Binary; the release profile keeps debug = `"line-tables-only`""
}
# dove.exe has no console: PowerShell waits for it and reads its output only in a pipeline.
$reported = (& $Binary --version | Out-String).Trim()
if ($reported -ne "dove $version") {
    throw "$Binary says `"$reported`", not `"dove $version`""
}

$out = Join-Path (Get-Location) 'target\windows'
if (Test-Path $out) { Remove-Item $out -Recurse -Force }
New-Item $out -ItemType Directory | Out-Null
$exe = Join-Path $out 'dove.exe'
Copy-Item -LiteralPath $Binary $exe

$setupArguments = "/DAppVersion=$version", "/DSourceExe=$exe", "/DOutputDir=$out", '/Q'
if ($dlib) {
    Write-Host 'Signing with Azure Trusted Signing'
    $signtool = Find-SignTool
    # The certificates live three days: the timestamp is what keeps a signature valid.
    $options = '/fd', 'SHA256', '/tr', 'http://timestamp.acs.microsoft.com', '/td', 'SHA256'
    Invoke-Tool $signtool (@('sign') + $options + @('/dlib', $dlib, '/dmdf', $metadata, $exe))
    # Inno Setup runs this on the uninstaller and on the setup: $q is a quote, $f the file.
    $setupArguments += '/DSigned',
        "/Sdovesign=`$q$signtool`$q sign $options /dlib `$q$dlib`$q /dmdf `$q$metadata`$q `$f"
} else {
    Write-Host 'Not signing (no WINDOWS_SIGNING_DLIB)'
}

Write-Host "Creating $name-setup.exe"
Invoke-Tool $iscc ($setupArguments + 'tools\release\windows\dove.iss')
Compress-Archive -LiteralPath $exe -DestinationPath (Join-Path $out "$name.zip")
Compress-Archive -LiteralPath $pdb -DestinationPath (Join-Path $out "$name.pdb.zip")

$sums = foreach ($file in "$name-setup.exe", "$name.zip", "$name.pdb.zip") {
    '{0}  {1}' -f (Get-FileHash (Join-Path $out $file) -Algorithm SHA256).Hash.ToLower(), $file
}
[IO.File]::WriteAllText((Join-Path $out 'SHA256SUMS'), (($sums -join "`n") + "`n"))
Write-Host 'Done:'
$sums
