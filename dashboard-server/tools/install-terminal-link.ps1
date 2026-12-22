# Registers the htdterm:// link so the dashboard's Terminal button opens "hoptodesk.exe --terminal <id>".
# Run once per technician PC as administrator (or as SYSTEM from Action1). Use -Remove to undo.
param([switch]$Remove)
$ErrorActionPreference = 'Stop'
$dir  = Join-Path $env:ProgramData 'HopToDeskDashboard'
$file = Join-Path $dir 'htd-terminal.ps1'
$key  = 'HKLM:\SOFTWARE\Classes\htdterm'

if ($Remove) {
    if (Test-Path $key) { Remove-Item $key -Recurse -Force }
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

New-Item -Path $key -Force | Out-Null
Set-ItemProperty -Path $key -Name '(default)' -Value 'URL:HopToDesk Terminal'
Set-ItemProperty -Path $key -Name 'URL Protocol' -Value ''
New-Item -Path "$key\shell\open\command" -Force | Out-Null
$cmd = 'powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "' + $file + '" "%1"'
Set-ItemProperty -Path "$key\shell\open\command" -Name '(default)' -Value $cmd
Write-Output 'htdterm link installed.'
