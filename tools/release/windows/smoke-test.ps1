# Check the files bundle-windows.ps1 left in target\windows the way the people who download
# them meet them:
#   dove.exe            imports no C or C++ runtime DLL, so it needs no redistributable
#   the zip, the pdb    unpacked side by side: dove runs, and a crash log names source lines
#   the setup           installs silently, upgrades in place over a running dove, follows
#                       its PATH and desktop tasks, and uninstalls leaving nothing
#
# It installs dove into Program Files and removes it again: run it elevated, on a machine
# without dove installed (it refuses to start otherwise). The release workflow runs it on
# its runner. The doves it starts are test instances with a home folder of their own.
param([string]$Dir = (Join-Path $PSScriptRoot '..\..\..\target\windows'))

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$installDir = Join-Path $env:ProgramFiles 'dove'
$installed = Join-Path $installDir 'dove.exe'
$startMenu = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs\dove.lnk'
$desktop = Join-Path $env:PUBLIC 'Desktop\dove.lnk'
$silent = '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'

function Assert([bool]$Condition, [string]$What) {
    if (-not $Condition) { throw "FAILED: $What" }
    Write-Host "ok: $What"
}

function Get-Sha256([string]$File) {
    (Get-FileHash -LiteralPath $File -Algorithm SHA256).Hash
}

# dove's entries in "Installed apps", wherever a setup could have put one.
function Get-UninstallEntries {
    $roots = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall',
        'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall',
        'HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall'
    Get-ChildItem $roots -ErrorAction SilentlyContinue | Where-Object { $_.GetValue('DisplayName') -eq 'dove' }
}

# The PATH of all users as the registry holds it, %variables% unexpanded.
function Get-MachinePath {
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('SYSTEM\CurrentControlSet\Control\Session Manager\Environment')
    try {
        [pscustomobject]@{
            Value = $key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            Kind  = $key.GetValueKind('Path')
        }
    } finally {
        $key.Dispose()
    }
}

function Get-PathEntries([string]$Path) {
    $Path -split ';' | Where-Object { $_.TrimEnd('\') -ieq $installDir }
}

function Get-ShortcutTarget([string]$Shortcut) {
    (New-Object -ComObject WScript.Shell).CreateShortcut($Shortcut).TargetPath
}

# Run the setup or the uninstaller to its end; anything but success fails with its log.
function Invoke-Installer([string]$Exe, [string[]]$Arguments, [string]$Log) {
    $process = Start-Process $Exe -ArgumentList ($Arguments + "/LOG=`"$Log`"") -Wait -PassThru
    if ($process.ExitCode -ne 0) {
        if (Test-Path $Log) { Get-Content $Log | Write-Host }
        throw "$Exe exited with $($process.ExitCode)"
    }
}

# The processes that have a file open, as the Restart Manager counts them: what the setup
# and the uninstaller ask before they close dove.
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
using System.Text;

public static class RestartManager {
    [StructLayout(LayoutKind.Sequential)]
    struct RM_UNIQUE_PROCESS { public int Id; public FILETIME StartTime; }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct RM_PROCESS_INFO {
        public RM_UNIQUE_PROCESS Process;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string AppName;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)] public string ServiceShortName;
        public int ApplicationType;
        public uint AppStatus;
        public uint SessionId;
        [MarshalAs(UnmanagedType.Bool)] public bool Restartable;
    }

    [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)]
    static extern int RmStartSession(out uint session, int flags, StringBuilder key);
    [DllImport("rstrtmgr.dll")]
    static extern int RmEndSession(uint session);
    [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)]
    static extern int RmRegisterResources(uint session, uint files, string[] fileNames, uint applications, IntPtr applicationIds, uint services, string[] serviceNames);
    [DllImport("rstrtmgr.dll")]
    static extern int RmGetList(uint session, out uint needed, ref uint count, [In, Out] RM_PROCESS_INFO[] processes, ref uint rebootReasons);

    static void Check(int error, string what) {
        if (error != 0) throw new InvalidOperationException(what + " failed: " + error);
    }

    public static string[] Users(string file) {
        uint session;
        Check(RmStartSession(out session, 0, new StringBuilder(64)), "RmStartSession");
        try {
            Check(RmRegisterResources(session, 1, new[] { file }, 0, IntPtr.Zero, 0, null), "RmRegisterResources");
            uint needed = 0, count = 0, reasons = 0;
            const int MoreData = 234;
            int error = RmGetList(session, out needed, ref count, null, ref reasons);
            var processes = new RM_PROCESS_INFO[needed];
            while (error == MoreData) {
                processes = new RM_PROCESS_INFO[needed];
                count = needed;
                error = RmGetList(session, out needed, ref count, processes, ref reasons);
            }
            Check(error, "RmGetList");
            var users = new string[count];
            for (int i = 0; i < count; i++) users[i] = processes[i].Process.Id + " " + processes[i].AppName;
            return users;
        } finally {
            RmEndSession(session);
        }
    }
}
'@

# Start a test instance of dove (docs/automation.md) on a project of its own, or with
# -Shortcut the way that shortcut starts it, and wait until its window is open and it has
# its exe to itself.
function Start-Dove([string]$Exe, [string]$Shortcut) {
    $script:instances++
    $doveHome = Join-Path $scratch "home$script:instances"
    $project = Join-Path $doveHome 'project'
    $variables = @{
        DOVE_AUTOMATION = '1'
        DOVE_HOME       = $doveHome
        USERPROFILE     = $doveHome
        APPDATA         = Join-Path $doveHome 'AppData\Roaming'
        LOCALAPPDATA    = Join-Path $doveHome 'AppData\Local'
    }
    New-Item $project, $variables.APPDATA, $variables.LOCALAPPDATA -ItemType Directory | Out-Null
    Set-Content (Join-Path $project 'notes.txt') 'a project for the smoke test'
    $errors = Join-Path $doveHome 'stderr.log'
    $saved = @{}
    foreach ($name in $variables.Keys) {
        $saved[$name] = [Environment]::GetEnvironmentVariable($name)
        [Environment]::SetEnvironmentVariable($name, $variables[$name])
    }
    try {
        $dove = if ($Shortcut) {
            Start-Process $Shortcut -PassThru
        } else {
            Start-Process $Exe -ArgumentList '--new-instance', '--foreground', "`"$project`"" -PassThru `
                -RedirectStandardError $errors -RedirectStandardOutput (Join-Path $doveHome 'stdout.log')
        }
    } finally {
        foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) }
    }
    # The automation pipe serves the window from the moment it opens. Windows also opens an
    # exe it has not seen before for a moment after it starts (its inventory service does,
    # virus scanners do), and the Restart Manager cannot close those: the dove a setup meets
    # has been running for longer than that.
    $deadline = (Get-Date).AddSeconds(120)
    while ($true) {
        $served = [IO.Directory]::GetFiles('\\.\pipe\') -contains "\\.\pipe\dove-automation-$($dove.Id)"
        $users = [RestartManager]::Users($Exe)
        if ($served -and $users.Count -eq 1 -and $users[0].StartsWith("$($dove.Id) ")) { break }
        if ($dove.HasExited -or (Get-Date) -gt $deadline) {
            Get-Content $errors -ErrorAction SilentlyContinue | Write-Host
            throw "$Exe did not open a window and settle; its exe is open in: $($users -join ', ')"
        }
        Start-Sleep -Milliseconds 250
    }
    [pscustomobject]@{ Process = $dove; Home = $doveHome }
}

# One automation request to a test instance; its answer, or nothing when dove went away.
function Send-Dove($Dove, [string]$Request) {
    $pipe = New-Object IO.Pipes.NamedPipeClientStream('.', "dove-automation-$($Dove.Process.Id)", [IO.Pipes.PipeDirection]::InOut)
    try {
        $pipe.Connect(10000)
        $bytes = [Text.Encoding]::UTF8.GetBytes($Request + "`n")
        $pipe.Write($bytes, 0, $bytes.Length)
        (New-Object IO.StreamReader($pipe)).ReadLine()
    } catch [IO.IOException] {
    } finally {
        $pipe.Dispose()
    }
}

function Assert-Answers($Dove, [string]$What) {
    $state = Send-Dove $Dove '{"cmd":"state"}'
    Assert ($state -and ($state | ConvertFrom-Json).ok) $What
}

# Every process this test started from its scratch folder or from the install.
function Stop-TestDoves {
    Get-Process | Where-Object {
        $_.Path -and ($_.Path.StartsWith($scratch, 'OrdinalIgnoreCase') -or $_.Path.StartsWith($installDir, 'OrdinalIgnoreCase'))
    } | Stop-Process -Force
}

$principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'smoke-test.ps1 installs dove for all users: run it elevated'
}
if ((Test-Path $installDir) -or @(Get-UninstallEntries).Count) {
    throw 'dove is installed on this machine, and this test ends by uninstalling it: run it elsewhere'
}

$Dir = (Resolve-Path -LiteralPath $Dir).Path
Push-Location (Join-Path $PSScriptRoot '..\..\..')
try {
    $pkgid = cargo pkgid --locked -p dove
    if ($LASTEXITCODE -ne 0) { throw 'cargo pkgid failed' }
} finally {
    Pop-Location
}
$version = $pkgid -replace '^.*[#@]', ''
$exe = Join-Path $Dir 'dove.exe'
$setup = Join-Path $Dir "dove-$version-x64-setup.exe"
$zip = Join-Path $Dir "dove-$version-x64.zip"
$symbols = Join-Path $Dir "dove-$version-x64.pdb.zip"
foreach ($file in $exe, $setup, $zip, $symbols) {
    Assert (Test-Path -LiteralPath $file) "$file exists"
}
$built = Get-Sha256 $exe

$scratch = Join-Path $Dir "smoke-$PID"
New-Item $scratch -ItemType Directory | Out-Null
$instances = 0
$before = Get-MachinePath
try {
    Write-Host "`n== dove.exe needs no runtime"
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    $dumpbin = & $vswhere -latest -products * -find 'VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe' | Select-Object -Last 1
    if (-not $dumpbin) { throw 'dumpbin.exe not found: install the MSVC build tools' }
    $imports = @(& $dumpbin /nologo /dependents $exe | Where-Object { $_ -match '^\s+\S+\.dll\s*$' } | ForEach-Object { $_.Trim() })
    Write-Host "imports: $($imports -join ' ')"
    Assert ($imports.Count -gt 0) 'dumpbin lists the DLLs dove.exe imports'
    $runtimes = @($imports | Where-Object { $_ -match '^(vcruntime|msvcp|ucrtbase|api-ms-win-crt|vcomp|concrt)' })
    Assert ($runtimes.Count -eq 0) "none of them is a C or C++ runtime (VCRUNTIME, MSVCP, UCRT, OpenMP) $runtimes"

    Write-Host "`n== the zip and the pdb zip"
    $portable = Join-Path $scratch 'portable'
    Expand-Archive -LiteralPath $zip -DestinationPath $portable
    Assert ((Get-ChildItem $portable -Recurse -Name) -join ' ' -eq 'dove.exe') "$(Split-Path $zip -Leaf) holds dove.exe alone"
    Assert ((Get-Sha256 (Join-Path $portable 'dove.exe')) -eq $built) 'it is the dove.exe the setup installs'
    Expand-Archive -LiteralPath $symbols -DestinationPath $portable
    Assert ((Get-ChildItem $portable -Recurse -Name | Sort-Object) -join ' ' -eq 'dove.exe dove.pdb') "$(Split-Path $symbols -Leaf) holds dove.pdb alone"
    $dove = Start-Dove (Join-Path $portable 'dove.exe')
    Assert-Answers $dove 'the unzipped dove opens a window and answers'
    Send-Dove $dove '{"cmd":"panic"}' | Out-Null
    $crashes = Join-Path $dove.Home 'AppData\Roaming\dove\crashes\*.txt'
    $deadline = (Get-Date).AddSeconds(60)
    while (-not (Test-Path $crashes) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 250 }
    if (-not $dove.Process.WaitForExit(15000)) { $dove.Process.Kill() }
    $crash = Get-Content $crashes -Raw
    Assert ($crash -match 'message: automation: a forced test panic') 'a panic leaves a crash log'
    $frame = [regex]::Match($crash, 'dove::automation\S*\s+at \S.*\\crates\\dove\\src\\automation\\\S+\.rs:\d+')
    Assert $frame.Success "with dove.pdb beside the exe its backtrace names functions and lines: $($frame.Value -replace '\s+', ' ')"

    Write-Host "`n== install"
    Invoke-Installer $setup $silent (Join-Path $scratch 'install.log')
    Assert ((Get-ChildItem $installDir -Name | Sort-Object) -join ' ' -eq 'dove.exe unins000.dat unins000.exe') "$installDir holds dove.exe and the uninstaller, nothing else"
    Assert ((Get-Sha256 $installed) -eq $built) 'the installed dove.exe is the built one'
    $reported = (& $installed --version | Out-String).Trim()
    Assert ($reported -eq "dove $version") "`"$installed`" --version prints `"$reported`""
    Assert ((Get-ShortcutTarget $startMenu) -eq $installed) 'the Start menu shortcut opens it'
    $dove = Start-Dove $installed -Shortcut $startMenu
    $root = (Send-Dove $dove '{"cmd":"state"}' | ConvertFrom-Json).workspace.root
    Assert ($root -ieq $dove.Home) "opened from it with no project yet, dove shows the home folder, not $installDir"
    Send-Dove $dove '{"cmd":"quit"}' | Out-Null
    Assert ($dove.Process.WaitForExit(15000)) 'and closes when told to quit'
    Assert (-not (Test-Path $desktop)) 'no desktop icon unless asked for'
    $entries = @(Get-UninstallEntries)
    Assert ($entries.Count -eq 1) 'one entry in Installed apps'
    Assert ($entries[0].Name -like 'HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\*') 'for all users, as a 64-bit app'
    Assert ($entries[0].GetValue('DisplayVersion') -eq $version) "saying version $version"
    Assert (@(Get-PathEntries (Get-MachinePath).Value).Count -eq 1) 'the PATH of all users has one entry for dove'

    Write-Host "`n== upgrade in place, dove running"
    # Stand in for an older build: one more byte, so a replaced file shows. The exe that
    # just ran stays open for a moment (its process ending, a virus scanner reading it).
    $deadline = (Get-Date).AddSeconds(60)
    while ($true) {
        try {
            $stream = [IO.File]::Open($installed, [IO.FileMode]::Append)
            break
        } catch [IO.IOException] {
            if ((Get-Date) -gt $deadline) { throw }
            Start-Sleep -Milliseconds 500
        }
    }
    $stream.WriteByte(0)
    $stream.Dispose()
    Assert ((Get-Sha256 $installed) -ne $built) 'the installed dove.exe now differs from the setup''s'
    $dove = Start-Dove $installed
    Assert-Answers $dove 'the installed dove opens a window and answers'
    Invoke-Installer $setup ($silent + '/MERGETASKS=desktopicon') (Join-Path $scratch 'upgrade.log')
    Assert ($dove.Process.WaitForExit(5000)) 'the setup closed the running dove'
    Assert ((Get-Sha256 $installed) -eq $built) 'and replaced dove.exe'
    Assert (@(Get-UninstallEntries).Count -eq 1) 'still one entry in Installed apps'
    Assert (@(Get-PathEntries (Get-MachinePath).Value).Count -eq 1) 'still one PATH entry'
    Assert ((Get-ShortcutTarget $desktop) -eq $installed) 'the desktop icon task added its shortcut'

    Write-Host "`n== the PATH task"
    Invoke-Installer $setup ($silent + '/MERGETASKS=!addtopath') (Join-Path $scratch 'path-off.log')
    Assert ((Get-MachinePath).Value -ceq $before.Value) 'a setup run without the task takes the entry off: PATH is what it was'
    Invoke-Installer $setup ($silent + '/MERGETASKS=addtopath') (Join-Path $scratch 'path-on.log')
    Assert (@(Get-PathEntries (Get-MachinePath).Value).Count -eq 1) 'and with it puts one back'

    Write-Host "`n== uninstall, dove running"
    $dove = Start-Dove $installed
    $uninstaller = @(Get-UninstallEntries)[0].GetValue('UninstallString').Trim('"')
    Invoke-Installer $uninstaller $silent (Join-Path $scratch 'uninstall.log')
    Assert ($dove.Process.WaitForExit(5000)) 'the uninstaller closed the running dove'
    Assert (-not (Test-Path $installDir)) "$installDir is gone"
    Assert (-not (Test-Path $startMenu)) 'the Start menu shortcut is gone'
    Assert (-not (Test-Path $desktop)) 'the desktop icon is gone'
    Assert (@(Get-UninstallEntries).Count -eq 0) 'no entry in Installed apps'
    $after = Get-MachinePath
    Assert (($after.Value -ceq $before.Value) -and ($after.Kind -eq $before.Kind)) 'PATH is what it was before the install'
    Write-Host "`nAll checks passed for dove $version."
} finally {
    Stop-TestDoves
    # A failed run must not leave dove installed.
    $leftover = Join-Path $installDir 'unins000.exe'
    if (Test-Path $leftover) {
        Write-Host 'Removing the install the failed test left'
        Start-Process $leftover -ArgumentList $silent -Wait
    }
    Remove-Item $scratch -Recurse -Force -ErrorAction SilentlyContinue
}
