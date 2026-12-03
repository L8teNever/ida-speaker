# Startet das Wake-Word-Training unter Windows in WSL2 (Ubuntu).
#   irm https://raw.githubusercontent.com/L8teNever/ida-speaker/main/tools/wakeword/train-windows.ps1 | iex
# Beim ersten Mal wird WSL installiert: danach neu starten, Ubuntu einmal öffnen
# (Benutzername + Passwort festlegen) und den Befehl nochmal ausführen.
$ErrorActionPreference = 'Stop'
$url = 'https://raw.githubusercontent.com/L8teNever/ida-speaker/main/tools/wakeword/train.sh'

$distros = ''
try { $distros = ((wsl.exe -l -q) -join "`n") -replace "`0", '' } catch {}
if ($distros -notmatch 'Ubuntu') {
    Write-Host 'WSL/Ubuntu fehlt, wird installiert (Admin-Rechte noetig) ...' -ForegroundColor Cyan
    Start-Process wsl.exe -ArgumentList '--install', '-d', 'Ubuntu' -Verb RunAs -Wait
    Write-Host ''
    Write-Host 'Jetzt: PC neu starten, "Ubuntu" aus dem Startmenue oeffnen, Benutzername + Passwort festlegen,' -ForegroundColor Yellow
    Write-Host 'dann diesen Befehl nochmal ausfuehren.' -ForegroundColor Yellow
    return
}

$distro = ($distros -split "`n" | Where-Object { $_ -match 'Ubuntu' } | Select-Object -First 1).Trim()
wsl.exe -d $distro -- bash -lc "curl -fsSL $url -o ~/train-lucy.sh && bash ~/train-lucy.sh"
