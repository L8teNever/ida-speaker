# Startet das Wake-Word-Training unter Windows in WSL2 (Ubuntu). Geht auf jedem PC mit NVIDIA-Grafikkarte:
#   irm https://raw.githubusercontent.com/L8teNever/ida-speaker/main/tools/wakeword/train-windows.ps1 | iex
# Trainiert "stella" und danach "stella-stop". Anders: vorher z. B. $env:WW_ARGS = 'stella --bis 18:00'
# Beim ersten Mal wird WSL installiert: danach neu starten, Ubuntu einmal oeffnen
# (Benutzername + Passwort festlegen) und den Befehl nochmal ausfuehren.
# (Nur ASCII in dieser Datei: Windows PowerShell 5 liest sie sonst falsch.)
$ErrorActionPreference = 'Stop'
$url = 'https://raw.githubusercontent.com/L8teNever/ida-speaker/main/tools/wakeword/train.sh'
$wwArgs = if ($env:WW_ARGS) { $env:WW_ARGS } else { 'stella stella-stop' }

if (-not (Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue)) {
    Write-Host 'Keine NVIDIA-Grafikkarte bzw. kein NVIDIA-Treiber gefunden. AMD und Intel gehen hier nicht.' -ForegroundColor Red
    return
}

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

# WSL bekommt sonst nur die Haelfte vom RAM und stuerzt beim Training ab
$cfg = Join-Path $env:USERPROFILE '.wslconfig'
if (-not (Test-Path $cfg)) {
    $ram = [math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB)
    $mem = [math]::Max(6, $ram - 5)
    $swap = [math]::Max(8, 27 - $mem)
    "[wsl2]`r`nmemory=${mem}GB`r`nswap=${swap}GB" | Set-Content -Encoding ascii $cfg
    Write-Host "WSL darf jetzt $mem GB RAM + $swap GB Auslagerung nutzen, starte WSL neu ..." -ForegroundColor Cyan
    wsl.exe --shutdown
}

foreach ($d in 'wecken', 'stopp', 'anderes') { New-Item -ItemType Directory -Force "C:\stella-aufnahmen\$d" | Out-Null }

Write-Host 'Dieses Fenster offen lassen, bis das Training fertig ist.' -ForegroundColor Yellow
wsl.exe -d $distro -- bash -lc "curl -fsSL $url -o ~/train-wakeword.sh && bash ~/train-wakeword.sh $wwArgs"
