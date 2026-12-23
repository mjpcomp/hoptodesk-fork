'use strict';
// Run from dashboard-server:  node patch-terminal-reg.js
// The terminal link installer writes the registry with reg.exe and skips the write when the link is already right.
// Every edit is checked first; if any anchor is missing or a result has a syntax error, nothing is written.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DATA = {"edits": [{"file": "tools/install-terminal-link.ps1", "op": "create", "text": "# Registers the htdterm:// link so the dashboard's Terminal button opens \"hoptodesk.exe --terminal <id>\".\n# Run once per technician PC. If it is not already running as an administrator it asks for approval (UAC) and\n# restarts itself elevated. As SYSTEM (for example from Action1) it just runs. Use -Remove to undo.\n# It writes the registry with reg.exe and skips the write when the right link is already there.\nparam([switch]$Remove, [switch]$Elevated)\n$ErrorActionPreference = 'Stop'\n\n$identity = [Security.Principal.WindowsIdentity]::GetCurrent()\n$isAdmin = ([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)\nif (-not $isAdmin) {\n    if (-not $PSCommandPath) {\n        Write-Output 'This needs administrator rights. Save it as a .ps1 file and run it again, or start PowerShell as administrator.'\n        exit 1\n    }\n    $argList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('\"' + $PSCommandPath + '\"'), '-Elevated')\n    if ($Remove) { $argList += '-Remove' }\n    try {\n        $p = Start-Process -FilePath (Get-Process -Id $PID).Path -ArgumentList $argList -Verb RunAs -Wait -PassThru\n    } catch {\n        Write-Output 'Administrator approval was not given. Nothing was changed.'\n        exit 1\n    }\n    if ($p.ExitCode -eq 0) { Write-Output 'Done.' } else { Write-Output ('The elevated run failed (exit code ' + $p.ExitCode + ').') }\n    exit $p.ExitCode\n}\n\nfunction Invoke-Reg([string[]]$RegArgs) {\n    $p = Start-Process -FilePath (Join-Path $env:SystemRoot 'System32\\reg.exe') -ArgumentList $RegArgs -Wait -PassThru -WindowStyle Hidden\n    return $p.ExitCode\n}\n\nfunction Install-TerminalLink {\n    $dir  = Join-Path $env:ProgramData 'HopToDeskDashboard'\n    $file = Join-Path $dir 'htd-terminal.ps1'\n    $key  = 'HKLM:\\SOFTWARE\\Classes\\htdterm'\n    $regKey = 'HKLM\\SOFTWARE\\Classes\\htdterm'\n\n    if ($Remove) {\n        [void](Invoke-Reg @('delete', $regKey, '/f'))\n        if (Test-Path $file) { Remove-Item $file -Force }\n        Write-Output 'htdterm link removed.'\n        return\n    }\n\n    New-Item -ItemType Directory -Path $dir -Force | Out-Null\n    $handler = @'\nparam([string]$Url)\n$id = [uri]::UnescapeDataString(($Url -replace '^htdterm:/*', '').Trim('/'))\nif ($id -notmatch '^[0-9A-Za-z_.@-]{1,40}$') { exit 1 }\n$candidates = @(\n    (Join-Path $env:ProgramFiles 'HopToDesk\\hoptodesk.exe'),\n    (Join-Path ${env:ProgramFiles(x86)} 'HopToDesk\\hoptodesk.exe'),\n    (Join-Path $env:LOCALAPPDATA 'HopToDesk\\hoptodesk.exe')\n)\n$exe = $candidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1\nif (-not $exe) { exit 2 }\nStart-Process -FilePath $exe -ArgumentList @('--terminal', $id)\n'@\n    Set-Content -Path $file -Value $handler -Encoding ASCII\n\n    $cmd = 'powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"' + $file + '\" \"%1\"'\n    $current = $null\n    try { $current = (Get-ItemProperty -Path \"$key\\shell\\open\\command\" -ErrorAction Stop).'(default)' } catch { $current = $null }\n    $hasProto = $false\n    try { $hasProto = $null -ne (Get-ItemProperty -Path $key -Name 'URL Protocol' -ErrorAction Stop).'URL Protocol' } catch { $hasProto = $false }\n    if ($current -eq $cmd -and $hasProto) {\n        Write-Output 'htdterm link is already installed. Handler file refreshed.'\n        return\n    }\n\n    # reg.exe import is used because the PowerShell registry provider is refused on some managed PCs.\n    $esc = $cmd.Replace('\\', '\\\\').Replace('\"', '\\\"')\n    $reg = @(\n        'Windows Registry Editor Version 5.00',\n        '',\n        '[HKEY_LOCAL_MACHINE\\SOFTWARE\\Classes\\htdterm]',\n        '@=\"URL:HopToDesk Terminal\"',\n        '\"URL Protocol\"=\"\"',\n        '',\n        '[HKEY_LOCAL_MACHINE\\SOFTWARE\\Classes\\htdterm\\shell\\open\\command]',\n        ('@=\"' + $esc + '\"'),\n        ''\n    ) -join \"`r`n\"\n    $regFile = Join-Path $dir 'htdterm.reg'\n    Set-Content -Path $regFile -Value $reg -Encoding Unicode\n    try {\n        $rc = Invoke-Reg @('import', ('\"' + $regFile + '\"'))\n    } finally {\n        Remove-Item $regFile -Force -ErrorAction SilentlyContinue\n    }\n    if ($rc -ne 0) { throw ('reg.exe could not write the link (exit code ' + $rc + ').') }\n    Write-Output 'htdterm link installed.'\n}\n\n$code = 0\ntry { Install-TerminalLink } catch { Write-Output ('Failed: ' + $_.Exception.Message); $code = 1 }\nif ($Elevated) { Read-Host 'Press Enter to close this window' | Out-Null }\nexit $code\n"}], "markers": {"tools/install-terminal-link.ps1": "function Invoke-Reg"}};

function syntaxOk(file, text) {
  let code = text;
  if (file.endsWith('.json')) { try { JSON.parse(text); return null; } catch (e) { return file + ': ' + e.message; } }
  if (!file.endsWith('.js') && !file.endsWith('.html')) return null;
  if (file.endsWith('.html')) {
    const scripts = [...text.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
    code = scripts[scripts.length - 1] || '';
  }
  const tmp = path.join(os.tmpdir(), 'patch-terminal-reg-' + process.pid + '.js');
  fs.writeFileSync(tmp, code);
  const r = spawnSync(process.execPath, ['--check', tmp], { encoding: 'utf8' });
  fs.unlinkSync(tmp);
  return r.status === 0 ? null : r.stderr.split('\n').slice(0, 6).join('\n');
}

const count = (s, f) => s.split(f).length - 1;
const files = [...new Set(DATA.edits.map((e) => e.file))];
const out = [];
try {
  for (const file of files) {
    const p = path.join(__dirname, file);
    let s = fs.existsSync(p) ? fs.readFileSync(p, 'utf8') : '';
    const crlf = s.includes('\r\n');
    if (crlf) s = s.replace(/\r\n/g, '\n');
    if (s.includes(DATA.markers[file])) { console.log(file + ': already patched'); continue; }
    for (const e of DATA.edits.filter((x) => x.file === file)) {
      if (e.op === 'create') { s = e.text; continue; }
      if (e.op === 'append') { s = s.replace(/\n*$/, '\n') + e.text; continue; }
      const f = e.op === 'slice' ? e.from : e.find;
      if (count(s, f) !== 1) throw new Error(file + ': cannot find the place for: ' + f.slice(0, 70) + ' (' + count(s, f) + ' matches)');
      if (e.op === 'replace') { s = s.replace(f, () => e.replace); continue; }
      const a = s.indexOf(e.from);
      const b = s.indexOf(e.to, a + e.from.length);
      if (b < 0 || count(s, e.to) !== 1) throw new Error(file + ': cannot find the end of the section: ' + e.to.slice(0, 70));
      s = s.slice(0, a) + e.replace + s.slice(b);
    }
    const bad = syntaxOk(file, s);
    if (bad) throw new Error(file + ' would have a syntax error:\n' + bad);
    out.push({ p, text: crlf ? s.replace(/\n/g, '\r\n') : s, file });
  }
  for (const o of out) { fs.writeFileSync(o.p, o.text); console.log('patched ' + o.file); }
  if (!out.length) console.log('nothing to do');
} catch (err) {
  console.error('No files were changed.\n' + err.message);
  process.exit(1);
}
