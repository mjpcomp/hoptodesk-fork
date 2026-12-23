# Registers the htdterm:// link so the dashboard's Terminal button opens "hoptodesk.exe --terminal <id>".
# Run once per technician PC. If it is not already running as an administrator it asks for approval (UAC) and
# restarts itself elevated. As SYSTEM (for example from Action1) it just runs. Use -Remove to undo.
# It writes the registry with reg.exe and skips the write when the right link is already there.
param([switch]$Remove, [switch]$Elevated)
$ErrorActionPreference = 'Stop'

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$isAdmin = ([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    if (-not $PSCommandPath) {
        Write-Output 'This needs administrator rights. Save it as a .ps1 file and run it again, or start PowerShell as administrator.'
        exit 1
    }
    $argList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('"' + $PSCommandPath + '"'), '-Elevated')
    if ($Remove) { $argList += '-Remove' }
    try {
        $p = Start-Process -FilePath (Get-Process -Id $PID).Path -ArgumentList $argList -Verb RunAs -Wait -PassThru
    } catch {
        Write-Output 'Administrator approval was not given. Nothing was changed.'
        exit 1
    }
    if ($p.ExitCode -eq 0) { Write-Output 'Done.' } else { Write-Output ('The elevated run failed (exit code ' + $p.ExitCode + ').') }
    exit $p.ExitCode
}

function Invoke-Reg([string[]]$RegArgs) {
    $p = Start-Process -FilePath (Join-Path $env:SystemRoot 'System32\reg.exe') -ArgumentList $RegArgs -Wait -PassThru -WindowStyle Hidden
    return $p.ExitCode
}

function Install-TerminalLink {
    $dir  = Join-Path $env:ProgramData 'HopToDeskDashboard'
    $file = Join-Path $dir 'htd-terminal.ps1'
    $key  = 'HKLM:\SOFTWARE\Classes\htdterm'
    $regKey = 'HKLM\SOFTWARE\Classes\htdterm'

    if ($Remove) {
        [void](Invoke-Reg @('delete', $regKey, '/f'))
        if (Test-Path $file) { Remove-Item $file -Force }
        Write-Output 'htdterm link removed.'
        return
    }

    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    $handler = @'
param([string]$Url)
$id = [uri]::UnescapeDataString(($Url -replace '^htdterm:/*', '').Trim('/'))
if ($id -notmatch '^[0-9A-Za-z_.@-]{1,40}$') { exit 1 }
$candidates = @(
    (Join-Path $env:ProgramFiles 'HopToDesk\hoptodesk.exe'),
    (Join-Path ${env:ProgramFiles(x86)} 'HopToDesk\hoptodesk.exe'),
    (Join-Path $env:LOCALAPPDATA 'HopToDesk\hoptodesk.exe')
)
$exe = $candidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $exe) { exit 2 }
Start-Process -FilePath $exe -ArgumentList @('--terminal', $id)
'@
    Set-Content -Path $file -Value $handler -Encoding ASCII

    $cmd = 'powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "' + $file + '" "%1"'
    $current = $null
    try { $current = (Get-ItemProperty -Path "$key\shell\open\command" -ErrorAction Stop).'(default)' } catch { $current = $null }
    $hasProto = $false
    try { $hasProto = $null -ne (Get-ItemProperty -Path $key -Name 'URL Protocol' -ErrorAction Stop).'URL Protocol' } catch { $hasProto = $false }
    if ($current -eq $cmd -and $hasProto) {
        Write-Output 'htdterm link is already installed. Handler file refreshed.'
        return
    }

    # reg.exe import is used because the PowerShell registry provider is refused on some managed PCs.
    $esc = $cmd.Replace('\', '\\').Replace('"', '\"')
    $reg = @(
        'Windows Registry Editor Version 5.00',
        '',
        '[HKEY_LOCAL_MACHINE\SOFTWARE\Classes\htdterm]',
        '@="URL:HopToDesk Terminal"',
        '"URL Protocol"=""',
        '',
        '[HKEY_LOCAL_MACHINE\SOFTWARE\Classes\htdterm\shell\open\command]',
        ('@="' + $esc + '"'),
        ''
    ) -join "`r`n"
    $regFile = Join-Path $dir 'htdterm.reg'
    Set-Content -Path $regFile -Value $reg -Encoding Unicode
    try {
        $rc = Invoke-Reg @('import', ('"' + $regFile + '"'))
    } finally {
        Remove-Item $regFile -Force -ErrorAction SilentlyContinue
    }
    if ($rc -ne 0) { throw ('reg.exe could not write the link (exit code ' + $rc + ').') }
    Write-Output 'htdterm link installed.'
}

$code = 0
try { Install-TerminalLink } catch { Write-Output ('Failed: ' + $_.Exception.Message); $code = 1 }
if ($Elevated) { Read-Host 'Press Enter to close this window' | Out-Null }
exit $code
