# Check the files bundle-windows.ps1 left in target\windows the way the people who download
# them meet them:
#   dove.exe            imports no C or C++ runtime DLL, so it needs no redistributable
#   the zip, the pdb    unpacked side by side: dove runs, and a crash log names source lines
#   the setup           installs silently, upgrades in place over a running dove, follows
#                       its PATH and desktop tasks, and uninstalls leaving nothing
#   the dove command    typed in a terminal, it is found on the PATH and prints there
#
# It installs dove into Program Files and removes it again: run it elevated, on a machine
# without dove installed (it refuses to start otherwise). The release workflow runs it on
# its runner, and a tag publishes nothing unless it passes: the workflow's pull-request
# paths list what it depends on in dove, so add to that list with any new dependency. The
# doves it starts are test instances with a home folder of their own.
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

# Run the setup or the uninstaller to its end; anything but -Expect as its exit code fails
# with its log. Five minutes is many times what either takes: past that it is stuck.
function Invoke-Installer([string]$Exe, [string[]]$Arguments, [string]$Log, [int]$Expect = 0) {
    $process = Start-Process $Exe -ArgumentList ($Arguments + "/LOG=`"$Log`"") -PassThru
    # Asked for now, or the exit code is not kept.
    $null = $process.Handle
    $ended = $process.WaitForExit(300000)
    if (-not $ended) {
        # Each runs as two processes: the exe, and a copy it puts in a temp folder and
        # starts (the setup's is-*.tmp\...setup.tmp, the uninstaller's copy of itself),
        # which does the work. Ending the exe alone would leave that one going on.
        & taskkill.exe /PID $process.Id /T /F | Write-Host
    }
    if (-not $ended -or $process.ExitCode -ne $Expect) {
        if (Test-Path $Log) { Get-Content $Log | Write-Host }
        if (-not $ended) { throw "$Exe was still running after five minutes" }
        throw "$Exe exited with $($process.ExitCode), not $Expect"
    }
}

# What the uninstaller's log says about closing dove.
function Get-CloseLog([string]$Log) {
    (Select-String -LiteralPath $Log -Pattern 'dove\.exe is open in: .*|RmShutdown: \d+' | ForEach-Object { $_.Matches[0].Value }) -join '; '
}

Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using Microsoft.Win32.SafeHandles;

// The processes that have a file open, as the Restart Manager counts them: what the setup
// and the uninstaller ask before they close dove.
public static class RestartManager {
    [StructLayout(LayoutKind.Sequential)]
    struct RM_UNIQUE_PROCESS { public int Id; public uint StartTimeLow, StartTimeHigh; }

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

// A console of its own for a command line, as a terminal gives one: a pseudoconsole, with
// none of the program's standard handles redirected.
public static class Terminal {
    [StructLayout(LayoutKind.Sequential)]
    struct COORD { public short X, Y; }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct STARTUPINFO {
        public int Size;
        public string Reserved, Desktop, Title;
        public int X, Y, XSize, YSize, XCountChars, YCountChars, FillAttribute, Flags;
        public short ShowWindow, Reserved2;
        public IntPtr Reserved3, StdInput, StdOutput, StdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct STARTUPINFOEX { public STARTUPINFO StartupInfo; public IntPtr AttributeList; }

    [StructLayout(LayoutKind.Sequential)]
    struct PROCESS_INFORMATION { public IntPtr Process, Thread; public int ProcessId, ThreadId; }

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CreatePipe(out SafeFileHandle read, out SafeFileHandle write, IntPtr attributes, int size);
    [DllImport("kernel32.dll")]
    static extern int CreatePseudoConsole(COORD size, SafeFileHandle input, SafeFileHandle output, uint flags, out IntPtr console);
    [DllImport("kernel32.dll")]
    static extern void ClosePseudoConsole(IntPtr console);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool InitializeProcThreadAttributeList(IntPtr list, int count, int flags, ref IntPtr size);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool UpdateProcThreadAttribute(IntPtr list, uint flags, IntPtr attribute, IntPtr value, IntPtr size, IntPtr previous, IntPtr returnSize);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool CreateProcessW(string application, StringBuilder commandLine, IntPtr processAttributes, IntPtr threadAttributes, bool inheritHandles, uint flags, IntPtr environment, string directory, ref STARTUPINFOEX startupInfo, out PROCESS_INFORMATION information);
    [DllImport("kernel32.dll")]
    static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);
    [DllImport("kernel32.dll")]
    static extern bool GetExitCodeProcess(IntPtr handle, out int exitCode);
    [DllImport("kernel32.dll")]
    static extern bool TerminateProcess(IntPtr handle, int exitCode);
    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr handle);

    // Run commandLine there and return what the console showed, escape sequences and all.
    public static string Run(string commandLine, int timeoutSeconds, out int exitCode) {
        SafeFileHandle inputRead, inputWrite, outputRead, outputWrite;
        if (!CreatePipe(out inputRead, out inputWrite, IntPtr.Zero, 0) || !CreatePipe(out outputRead, out outputWrite, IntPtr.Zero, 0))
            throw new Win32Exception();
        IntPtr console;
        int created = CreatePseudoConsole(new COORD { X = 200, Y = 50 }, inputRead, outputWrite, 0, out console);
        if (created != 0) throw new Win32Exception(created);
        inputRead.Dispose();
        outputWrite.Dispose();

        var shown = new StringBuilder();
        var reader = new Thread(() => {
            using (var stream = new FileStream(outputRead, FileAccess.Read)) {
                var buffer = new byte[4096];
                try {
                    int read;
                    while ((read = stream.Read(buffer, 0, buffer.Length)) > 0)
                        lock (shown) shown.Append(Encoding.UTF8.GetString(buffer, 0, read));
                } catch (IOException) {
                    // The console closed.
                }
            }
        });
        reader.IsBackground = true;
        reader.Start();

        IntPtr size = IntPtr.Zero;
        InitializeProcThreadAttributeList(IntPtr.Zero, 1, 0, ref size);
        var startup = new STARTUPINFOEX();
        startup.StartupInfo.Size = Marshal.SizeOf(typeof(STARTUPINFOEX));
        // STARTF_USESTDHANDLES with all three null: the console's own handles, not ours.
        startup.StartupInfo.Flags = 0x100;
        startup.AttributeList = Marshal.AllocHGlobal(size);
        const uint ExtendedStartupInfo = 0x00080000;
        IntPtr pseudoConsoleAttribute = (IntPtr)0x00020016;
        PROCESS_INFORMATION process;
        if (!InitializeProcThreadAttributeList(startup.AttributeList, 1, 0, ref size)
            || !UpdateProcThreadAttribute(startup.AttributeList, 0, pseudoConsoleAttribute, console, (IntPtr)IntPtr.Size, IntPtr.Zero, IntPtr.Zero)
            || !CreateProcessW(null, new StringBuilder(commandLine), IntPtr.Zero, IntPtr.Zero, false, ExtendedStartupInfo, IntPtr.Zero, null, ref startup, out process))
            throw new Win32Exception();

        bool ended = WaitForSingleObject(process.Process, (uint)timeoutSeconds * 1000) == 0;
        if (!ended) TerminateProcess(process.Process, 1);
        GetExitCodeProcess(process.Process, out exitCode);
        CloseHandle(process.Thread);
        CloseHandle(process.Process);
        // Closing waits for the console's host, which waits for whatever is still attached:
        // on a thread of its own, so that a console that will not close is said, not waited for.
        var closer = new Thread(() => ClosePseudoConsole(console));
        closer.IsBackground = true;
        closer.Start();
        bool closed = closer.Join(30000) && reader.Join(30000);
        inputWrite.Dispose();
        string text;
        lock (shown) text = shown.ToString();
        if (!ended) throw new TimeoutException(commandLine + " was still running after " + timeoutSeconds + " s; its console showed: " + text);
        if (!closed) throw new TimeoutException("the console of " + commandLine + " did not close; it showed: " + text);
        Marshal.FreeHGlobal(startup.AttributeList);
        return text;
    }
}

public static class Suspension {
    [DllImport("ntdll.dll")]
    public static extern int NtSuspendProcess(IntPtr process);
    [DllImport("ntdll.dll")]
    public static extern int NtResumeProcess(IntPtr process);
}

public static class PdbDiag {
    const uint SYMOPT_DEBUG = 0x80000000;
    const uint SYMOPT_LOAD_LINES = 0x00000010;
    const uint CBA_DEBUG_INFO = 0x10000000;

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    delegate bool SymCallback64(IntPtr hProcess, uint ActionCode, ulong CallbackData, ulong UserContext);

    [DllImport("dbghelp.dll", SetLastError = true)]
    static extern uint SymSetOptions(uint SymOptions);
    [DllImport("dbghelp.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool SymInitializeW(IntPtr hProcess, string UserSearchPath, bool fInvadeProcess);
    [DllImport("dbghelp.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool SymRegisterCallbackW64(IntPtr hProcess, SymCallback64 CallbackFunction, ulong UserContext);
    [DllImport("dbghelp.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern ulong SymLoadModuleExW(IntPtr hProcess, IntPtr hFile, string ImageName, string ModuleName, ulong BaseOfDll, uint DllSize, IntPtr Data, uint Flags);
    [DllImport("dbghelp.dll", SetLastError = true)]
    static extern bool SymCleanup(IntPtr hProcess);

    public static string Probe(string exePath, string searchPath) {
        var sb = new StringBuilder();
        IntPtr h = (IntPtr)0x12345678;
        SymSetOptions(SYMOPT_DEBUG | SYMOPT_LOAD_LINES);
        if (!SymInitializeW(h, searchPath, false)) {
            return "SymInitializeW failed: " + Marshal.GetLastWin32Error();
        }
        SymCallback64 cb = (proc, action, data, ctx) => {
            if (action == CBA_DEBUG_INFO && data != 0) {
                sb.Append(Marshal.PtrToStringUni((IntPtr)data));
                return true;
            }
            return false;
        };
        SymRegisterCallbackW64(h, cb, 0);
        ulong mod = SymLoadModuleExW(h, IntPtr.Zero, exePath, null, 0x140000000UL, 0, IntPtr.Zero, 0);
        int err = Marshal.GetLastWin32Error();
        GC.KeepAlive(cb);
        SymCleanup(h);
        sb.AppendLine();
        sb.AppendLine("SymLoadModuleExW=0x" + mod.ToString("X") + " lastErr=" + err);
        return sb.ToString();
    }
}
'@

# Set an environment variable of this process, or with no value remove it. (PowerShell
# hands .NET an empty string for $null, and since .NET 9 that sets the variable to "".)
function Set-Environment([string]$Name, $Value) {
    if ($null -eq $Value) { $Value = [NullString]::Value }
    [Environment]::SetEnvironmentVariable($Name, $Value)
}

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
    # dove reads provider keys from the environment wherever its home is: a test instance
    # gets none, so nothing it does can reach a provider on this machine's account.
    foreach ($name in [Environment]::GetEnvironmentVariables().Keys) {
        if ($name -match '(_API_KEY|_OAUTH_TOKEN)$') { $variables[$name] = $null }
    }
    New-Item $project, $variables.APPDATA, $variables.LOCALAPPDATA -ItemType Directory | Out-Null
    Set-Content (Join-Path $project 'notes.txt') 'a project for the smoke test'
    $errors = Join-Path $doveHome 'stderr.log'
    $saved = @{}
    foreach ($name in $variables.Keys) {
        $saved[$name] = [Environment]::GetEnvironmentVariable($name)
        Set-Environment $name $variables[$name]
    }
    try {
        $dove = if ($Shortcut) {
            Start-Process $Shortcut -PassThru
        } else {
            Start-Process $Exe -ArgumentList '--new-instance', '--foreground', "`"$project`"" -PassThru `
                -RedirectStandardError $errors -RedirectStandardOutput (Join-Path $doveHome 'stdout.log')
        }
    } finally {
        foreach ($name in $saved.Keys) { Set-Environment $name $saved[$name] }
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
# A dove that takes the request and says nothing for a minute fails the test.
function Send-Dove($Dove, [string]$Request) {
    $pipe = New-Object IO.Pipes.NamedPipeClientStream('.', "dove-automation-$($Dove.Process.Id)", [IO.Pipes.PipeDirection]::InOut)
    try {
        $pipe.Connect(10000)
        $bytes = [Text.Encoding]::UTF8.GetBytes($Request + "`n")
        $pipe.Write($bytes, 0, $bytes.Length)
        $answer = (New-Object IO.StreamReader($pipe)).ReadLineAsync()
        if (-not $answer.Wait(60000)) { throw "dove did not answer $Request within a minute" }
        $answer.Result
    } catch [IO.IOException] {
    } catch [AggregateException] {
        # The pipe broke while the answer was awaited: dove went away.
        if ($_.Exception.InnerException -isnot [IO.IOException]) { throw }
    } finally {
        $pipe.Dispose()
    }
}

function Assert-Answers($Dove, [string]$What) {
    $state = Send-Dove $Dove '{"cmd":"state"}'
    Assert ($state -and ($state | ConvertFrom-Json).ok) $What
}

# Run a command line in cmd.exe the way a newly opened terminal does: on a console of its
# own with nothing redirected, and with the PATH of all users plus this user's. The exit
# code, and what the console showed without its escape sequences.
function Invoke-InTerminal([string]$CommandLine) {
    $path = $env:Path
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
    try {
        $code = 0
        $shown = [Terminal]::Run("cmd.exe /d /s /c `"$CommandLine`"", 60, [ref]$code)
    } finally {
        $env:Path = $path
    }
    [pscustomobject]@{
        ExitCode = $code
        # Without the window title (OSC) and the cursor and colour sequences (CSI).
        Text     = $shown -replace '\x1b\][^\x07]*\x07' -replace '\x1b\[[0-9;?]*[ -/]*[@-~]'
    }
}

# Every process this test started from its scratch folder or from the install.
function Stop-TestDoves {
    Get-Process | Where-Object {
        $_.Path -and ($_.Path.StartsWith("$scratch\", 'OrdinalIgnoreCase') -or $_.Path.StartsWith("$installDir\", 'OrdinalIgnoreCase'))
    } | Stop-Process -Force
}

function Set-MachinePath($Value, [Microsoft.Win32.RegistryValueKind]$Kind) {
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('SYSTEM\CurrentControlSet\Control\Session Manager\Environment', $true)
    try {
        $key.SetValue('Path', $Value, $Kind)
    } finally {
        $key.Dispose()
    }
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
    Assert (Test-Path $crashes) 'a panic leaves a crash log'
    $crash = (Get-Content $crashes -Raw) -join "`n"
    # Any of dove's own frames with a file and a line: the symbols resolve.
    $frame = [regex]::Match($crash, '(?m)^\s*\d+: (dove::\S+)\s*\r?\n\s+at (\S.*:\d+)')
    if (-not $frame.Success) {
        Write-Host '--- crash log ---'
        Write-Host $crash
        Write-Host '--- end crash log ---'
        Write-Host '--- pdb diagnostics ---'
        $pExe = Join-Path $portable 'dove.exe'
        $pPdb = Join-Path $portable 'dove.pdb'
        Write-Host "portable exe=$((Get-Item $pExe).Length) pdb=$((Get-Item $pPdb).Length)"
        Write-Host "dbghelp.dll=$((Get-Item "$env:SystemRoot\System32\dbghelp.dll").VersionInfo.FileVersion)"
        Write-Host "pdb users: $([RestartManager]::Users($pPdb) -join ', ')"
        Write-Host "_NT_SYMBOL_PATH=$($env:_NT_SYMBOL_PATH) _NT_ALT_SYMBOL_PATH=$($env:_NT_ALT_SYMBOL_PATH)"
        $os = Get-CimInstance Win32_OperatingSystem
        Write-Host "FreePhysicalMemory=$([Math]::Round($os.FreePhysicalMemory/1024))MB FreeVirtualMemory=$([Math]::Round($os.FreeVirtualMemory/1024))MB"
        & $dumpbin /headers $pExe | Select-String -Pattern 'Debug Directories|Format: RSDS' -Context 0,3 | Out-String | Write-Host
        Write-Host ([PdbDiag]::Probe($pExe, $portable))
        $errLog = Join-Path $dove.Home 'stderr.log'
        if (Test-Path $errLog) { Write-Host "stderr.log: $((Get-Content $errLog -Raw))" }
        Write-Host '--- retry panic on same unpacked exe+pdb ---'
        $dove2 = Start-Dove $pExe
        Send-Dove $dove2 '{"cmd":"panic"}' | Out-Null
        $crashes2 = Join-Path $dove2.Home 'AppData\Roaming\dove\crashes\*.txt'
        $deadline2 = (Get-Date).AddSeconds(30)
        while (-not (Test-Path $crashes2) -and (Get-Date) -lt $deadline2) { Start-Sleep -Milliseconds 250 }
        if (-not $dove2.Process.WaitForExit(15000)) { $dove2.Process.Kill() }
        if (Test-Path $crashes2) {
            $crash2 = (Get-Content $crashes2 -Raw) -join "`n"
            $frame2 = [regex]::Match($crash2, '(?m)^\s*\d+: (dove::\S+)\s*\r?\n\s+at (\S.*:\d+)')
            Write-Host "retry matched=$($frame2.Success) frame=$($frame2.Groups[1].Value) at $($frame2.Groups[2].Value)"
            if (-not $frame2.Success) { Write-Host ($crash2.Substring(0, [Math]::Min(1200, $crash2.Length))) }
        }
        Write-Host '--- end pdb diagnostics ---'
    }
    Assert $frame.Success "with dove.pdb beside the exe its backtrace names dove's functions and lines: $($frame.Groups[1].Value) at $($frame.Groups[2].Value)"

    Write-Host "`n== install"
    Invoke-Installer $setup $silent (Join-Path $scratch 'install.log')
    Assert ((Get-ChildItem $installDir -Name | Sort-Object) -join ' ' -eq 'dove.exe unins000.dat unins000.exe') "$installDir holds dove.exe and the uninstaller, nothing else"
    Assert ((Get-Sha256 $installed) -eq $built) 'the installed dove.exe is the built one'
    $reported = (& $installed --version | Out-String).Trim()
    Assert ($reported -eq "dove $version") "`"$installed`" --version prints `"$reported`""
    $shown = Invoke-InTerminal 'dove --version'
    Assert ($shown.ExitCode -eq 0 -and $shown.Text -match "(?m)^dove $([regex]::Escape($version))\r?$") "`"dove --version`" run by cmd.exe in a new terminal, nothing redirected: found on the PATH, `"dove $version`" on the console, exit code 0"
    $redirected = Join-Path $scratch 'version.txt'
    $shown = Invoke-InTerminal "dove --version > `"$redirected`""
    Assert ((Get-Content $redirected -Raw).Trim() -eq "dove $version" -and $shown.Text -notmatch 'dove \d') 'redirected to a file there, it goes to the file and not to the console'
    $shown = Invoke-InTerminal 'dove --help'
    Assert ($shown.Text -match 'Usage: dove') '"dove --help" shows its usage on the console'
    $shown = Invoke-InTerminal "dove `"$scratch\no such folder`""
    Assert ($shown.ExitCode -eq 2 -and $shown.Text -match 'is not a folder') 'a folder that is none is said on the console, with exit code 2'
    Assert ((Get-ShortcutTarget $startMenu) -eq $installed) 'the Start menu shortcut opens it'
    $dove = Start-Dove $installed -Shortcut $startMenu
    # A first launch opens no folder (the first-launch screen picks one);
    # a later one with no project opens the folder it starts in, the home
    # folder. Never the install folder the shortcut would otherwise start in.
    $root = (Send-Dove $dove '{"cmd":"state"}' | ConvertFrom-Json).workspace.root
    Assert ((-not $root) -or ($root -ieq $dove.Home)) "opened from it with no project yet, dove opens no folder or the home folder, not $installDir (got `"$root`")"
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
    if ($env:GITHUB_ACTIONS) {
        # Only on a runner: this test dying here would leave a person's machine without its PATH.
        Set-MachinePath 1 DWord
        try {
            Invoke-Installer $setup ($silent + '/MERGETASKS=addtopath') (Join-Path $scratch 'path-unreadable.log')
            $kept = Get-MachinePath
            Assert ($kept.Kind -eq 'DWord' -and $kept.Value -eq 1) 'a PATH that is no text is left as it is, not replaced by dove''s folder'
        } finally {
            Set-MachinePath $before.Value $before.Kind
        }
    }
    Invoke-Installer $setup ($silent + '/MERGETASKS=addtopath') (Join-Path $scratch 'path-on.log')
    Assert (@(Get-PathEntries (Get-MachinePath).Value).Count -eq 1) 'and with it puts one back'

    Write-Host "`n== uninstall, dove not answering"
    $uninstaller = @(Get-UninstallEntries)[0].GetValue('UninstallString').Trim('"')
    $dove = Start-Dove $installed
    [Suspension]::NtSuspendProcess($dove.Process.Handle) | Out-Null
    $log = Join-Path $scratch 'uninstall-refused.log'
    $watch = [Diagnostics.Stopwatch]::StartNew()
    try {
        Invoke-Installer $uninstaller $silent $log -Expect 1
        $seconds = [Math]::Round($watch.Elapsed.TotalSeconds, 1)
    } finally {
        [Suspension]::NtResumeProcess($dove.Process.Handle) | Out-Null
        Stop-Process -Id $dove.Process.Id -Force -ErrorAction SilentlyContinue
    }
    if (-not $dove.Process.WaitForExit(30000)) { throw 'the suspended dove did not end when it was stopped' }
    Write-Host "the uninstaller's log: $(Get-CloseLog $log)"
    Assert ($seconds -lt 60) "a silent uninstall that cannot close dove ends with exit code 1 after $seconds s: one wait for dove, not one per retry"
    Assert ((Test-Path $installed) -and @(Get-UninstallEntries).Count -eq 1 -and @(Get-PathEntries (Get-MachinePath).Value).Count -eq 1) 'and removes nothing'

    Write-Host "`n== uninstall, dove running"
    if ($env:GITHUB_ACTIONS) {
        # Only on a runner: as Help > Install "dove" Command does, the folder on the user's own PATH.
        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        [Environment]::SetEnvironmentVariable('Path', $(if ($userPath) { "$userPath;$installDir" } else { $installDir }), 'User')
    }
    $dove = Start-Dove $installed
    $log = Join-Path $scratch 'uninstall.log'
    Invoke-Installer $uninstaller $silent $log
    Write-Host "the uninstaller's log: $(Get-CloseLog $log)"
    Assert ((Get-CloseLog $log) -match 'dove\.exe is open in: dove(;|$)') 'the uninstaller names what has dove.exe open: dove'
    Assert ($dove.Process.WaitForExit(5000)) 'the uninstaller closed the running dove'
    # The uninstaller hands the last of it, its own exe and the folder, to a copy of itself.
    $deadline = (Get-Date).AddSeconds(30)
    while ((Test-Path $installDir) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 250 }
    Assert (-not (Test-Path $installDir)) "$installDir is gone"
    Assert (-not (Test-Path $startMenu)) 'the Start menu shortcut is gone'
    Assert (-not (Test-Path $desktop)) 'the desktop icon is gone'
    Assert (@(Get-UninstallEntries).Count -eq 0) 'no entry in Installed apps'
    $after = Get-MachinePath
    Assert (($after.Value -ceq $before.Value) -and ($after.Kind -eq $before.Kind)) 'PATH is what it was before the install'
    Assert (@(Get-PathEntries ([Environment]::GetEnvironmentVariable('Path', 'User'))).Count -eq 0) 'the user''s own PATH has no entry for dove'
    Assert (-not (Test-Path 'HKCU:\Software\Classes\AppUserModelId\Dove.Editor')) 'the name and icon of dove''s notifications are no longer registered'
    Write-Host "`nAll checks passed for dove $version."
} finally {
    Stop-TestDoves
    # A failed run must not leave dove installed.
    $leftover = Join-Path $installDir 'unins000.exe'
    if (Test-Path $leftover) {
        Write-Host 'Removing the install the failed test left'
        (Start-Process $leftover -ArgumentList $silent -PassThru).WaitForExit(300000) | Out-Null
    }
    Remove-Item $scratch -Recurse -Force -ErrorAction SilentlyContinue
}
