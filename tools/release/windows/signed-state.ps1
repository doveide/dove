# Print "signed" if the setup and the zip's dove.exe that bundle-windows.ps1 left in
# target\windows both have a signature this machine trusts, else "unsigned".
param([string]$Dir = (Join-Path $PSScriptRoot '..\..\..\target\windows'))

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Get-Package([string]$Pattern) {
    $found = @(Get-ChildItem -Path (Join-Path $Dir $Pattern) -File)
    if ($found.Count -ne 1) { throw "$($found.Count) files match $Pattern in $Dir, not one" }
    $found[0].FullName
}

$setup = Get-Package 'dove-*-x64-setup.exe'
$zip = Get-Package 'dove-*-x64.zip'
$unpacked = Join-Path ([IO.Path]::GetTempPath()) "dove-signed-state-$([guid]::NewGuid())"
try {
    Expand-Archive -LiteralPath $zip -DestinationPath $unpacked
    $state = 'signed'
    foreach ($file in $setup, (Join-Path $unpacked 'dove.exe')) {
        $signature = Get-AuthenticodeSignature -LiteralPath $file
        Write-Host "$(Split-Path $file -Leaf): $($signature.Status)"
        if ($signature.Status -ne 'Valid') { $state = 'unsigned' }
    }
    $state
} finally {
    if (Test-Path -LiteralPath $unpacked) { Remove-Item -LiteralPath $unpacked -Recurse -Force }
}
