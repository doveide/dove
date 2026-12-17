# Build the binary for both the standalone bundler and the release workflow.
param([string]$TargetDir = 'target')

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$encoding = [Console]::OutputEncoding
try {
    [Console]::OutputEncoding = [Text.Encoding]::UTF8
    $commit = @(git --no-replace-objects log -1 --no-show-signature --no-notes --encoding=UTF-8 --format='%H%n%s%n%cs' HEAD --)
    if ($LASTEXITCODE -ne 0) { throw 'git log HEAD failed' }
} finally {
    [Console]::OutputEncoding = $encoding
}

$buildEnv = @{
    DOVE_COMMIT = $commit[0]
    DOVE_COMMIT_SUBJECT = $commit[1]
    DOVE_COMMIT_DATE = $commit[2]
    GGML_NATIVE = 'OFF' # transcribe.cpp (ggml) for any x64 CPU (#59)
    TRANSCRIBE_CMAKE_ARGS = '-DGGML_NATIVE=OFF'
}
$previous = @{}
try {
    foreach ($name in $buildEnv.Keys) {
        $previous[$name] = [Environment]::GetEnvironmentVariable($name)
        [Environment]::SetEnvironmentVariable($name, $buildEnv[$name])
    }
    cargo build --release --locked -p dove --target-dir $TargetDir
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
} finally {
    foreach ($name in $previous.Keys) {
        $value = $previous[$name]
        # PowerShell coerces $null to an empty string, which .NET 9+ preserves.
        if ($null -eq $value) { $value = [NullString]::Value }
        [Environment]::SetEnvironmentVariable($name, $value)
    }
}
