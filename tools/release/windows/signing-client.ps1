# Fetch what bundle-windows.ps1 signs with into -Destination: Microsoft's Artifact Signing
# client for signtool (Azure Trusted Signing's new name), a pinned version checked against
# its SHA-256, and the metadata.json naming the account and certificate profile. Prints
# the two variables bundle-windows.ps1 reads:
#   WINDOWS_SIGNING_DLIB=...\bin\x64\Azure.CodeSigning.Dlib.dll
#   WINDOWS_SIGNING_METADATA=...\metadata.json
param(
    [Parameter(Mandatory)] [string]$Destination,
    [Parameter(Mandatory)] [string]$Endpoint,
    [Parameter(Mandatory)] [string]$Account,
    [Parameter(Mandatory)] [string]$CertificateProfile
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# Its DLL runs inside signtool with the signing identity: a new version means a new hash.
$version = '1.0.151'
$sha256 = '35375a4bc4e1102da729fc3d8d9925f774c3baae6b8b7ff6398d948ca9ab0d8a'

New-Item $Destination -ItemType Directory -Force | Out-Null
$Destination = (Resolve-Path -LiteralPath $Destination).Path
$package = Join-Path $Destination "client-$version.zip"
$ProgressPreference = 'SilentlyContinue'
Invoke-WebRequest "https://api.nuget.org/v3-flatcontainer/microsoft.artifactsigning.client/$version/microsoft.artifactsigning.client.$version.nupkg" -OutFile $package
$actual = (Get-FileHash -LiteralPath $package -Algorithm SHA256).Hash
if ($actual -ne $sha256) {
    throw "Microsoft.ArtifactSigning.Client $version has SHA-256 $($actual.ToLower()), not the pinned $sha256"
}
$client = Join-Path $Destination 'client'
if (Test-Path $client) { Remove-Item $client -Recurse -Force }
Expand-Archive -LiteralPath $package -DestinationPath $client
$dlib = Join-Path $client 'bin\x64\Azure.CodeSigning.Dlib.dll'

# The DLL is .NET code: without its runtime signtool fails with an error that names neither.
$wanted = (Get-Content ([IO.Path]::ChangeExtension($dlib, 'runtimeconfig.json')) -Raw | ConvertFrom-Json).runtimeOptions.framework
$major = [int]($wanted.version -split '\.')[0]
$runtimes = @(if (Get-Command dotnet -ErrorAction SilentlyContinue) { dotnet --list-runtimes })
if (-not ($runtimes | Where-Object { $_ -match "^$([regex]::Escape($wanted.name)) (\d+)\." -and [int]$Matches[1] -ge $major })) {
    $found = if ($runtimes) { $runtimes -join '; ' } else { 'none' }
    throw "The signing client needs the .NET runtime $major or newer ($($wanted.name), x64); this machine has: $found"
}

$metadata = Join-Path $Destination 'metadata.json'
@{
    Endpoint               = $Endpoint
    CodeSigningAccountName = $Account
    CertificateProfileName = $CertificateProfile
    # Sign in with AZURE_TENANT_ID, AZURE_CLIENT_ID and AZURE_CLIENT_SECRET, nothing else.
    ExcludeCredentials     = @(
        'ManagedIdentityCredential', 'WorkloadIdentityCredential', 'SharedTokenCacheCredential',
        'VisualStudioCredential', 'VisualStudioCodeCredential', 'AzureCliCredential',
        'AzurePowerShellCredential', 'AzureDeveloperCliCredential', 'InteractiveBrowserCredential'
    )
} | ConvertTo-Json | Set-Content -LiteralPath $metadata

"WINDOWS_SIGNING_DLIB=$dlib"
"WINDOWS_SIGNING_METADATA=$metadata"
