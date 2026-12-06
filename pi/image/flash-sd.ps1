# IDA Station: SD-Karte direkt vom PC beschreiben (Windows, PowerShell als Administrator).
# Aufruf (den Befehl zeigt IDA unter Einstellungen -> Lautsprecher -> SD-Karte):
#   & ([scriptblock]::Create((irm https://github.com/L8teNever/ida-speaker/releases/download/pi-latest/flash-sd.ps1))) -Ssid "MeinWLAN" -HostName "ida-station" -Room "Wohnzimmer"
# Das Skript holt das Image, laesst dich die Karte waehlen (nur USB/SD, nie die Systemplatte) und schreibt sie.
param(
    [string]$Ssid = "",
    [string]$HostName = "ida-station",
    [string]$Room = "",
    [string]$Country = "DE",
    [string]$Server = "",
    [string]$BoardToken = "",
    [string]$Url = "https://github.com/L8teNever/ida-speaker/releases/download/pi-latest/ida-station.img.gz"
)
$ErrorActionPreference = 'Stop'

$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) {
    Write-Host "Dieses Fenster hat keine Administrator-Rechte. Schliesse es, oeffne PowerShell per Rechtsklick -> 'Als Administrator ausfuehren' und fuege den Befehl erneut ein." -ForegroundColor Yellow
    return
}

Write-Host "`n=== IDA Station: SD-Karte beschreiben ===`n" -ForegroundColor Cyan

if (-not ('IdaRaw' -as [type])) {
    Add-Type -TypeDefinition @"
using System; using System.IO; using System.ComponentModel; using System.Runtime.InteropServices; using Microsoft.Win32.SafeHandles;
public static class IdaRaw {
    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern SafeFileHandle CreateFile(string name, uint access, uint share, IntPtr sec, uint disp, uint flags, IntPtr tmpl);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool DeviceIoControl(SafeFileHandle h, uint code, IntPtr inb, uint inSize, IntPtr outb, uint outSize, out uint ret, IntPtr ov);
    public static FileStream Open(string path) {
        SafeFileHandle h = CreateFile(path, 0xC0000000u, 3u, IntPtr.Zero, 3u, 0x80000000u, IntPtr.Zero);  // lesen+schreiben, WRITE_THROUGH
        if (h.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error(), "Oeffnen von " + path);
        uint ret; DeviceIoControl(h, 0x00090083u, IntPtr.Zero, 0, IntPtr.Zero, 0, out ret, IntPtr.Zero);   // FSCTL_ALLOW_EXTENDED_DASD_IO
        DeviceIoControl(h, 0x00090018u, IntPtr.Zero, 0, IntPtr.Zero, 0, out ret, IntPtr.Zero);              // FSCTL_LOCK_VOLUME (falls doch ein Laufwerk da ist)
        return new FileStream(h, FileAccess.ReadWrite, 1);
    }
}
"@
}

# 1) Karte waehlen (nur Wechseldatentraeger, nie das System)
$disks = @(Get-Disk | Where-Object { $_.BusType -in 'USB', 'SD', 'MMC' -and -not $_.IsSystem -and -not $_.IsBoot -and $_.Size -ge 3GB -and $_.Size -le 300GB })
if (-not $disks.Count) { Write-Host "Keine SD-Karte gefunden. Karte in den Kartenleser stecken und den Befehl noch einmal ausfuehren." -ForegroundColor Red; return }
Write-Host "Gefundene Laufwerke:"
foreach ($d in $disks) { Write-Host ("  [{0}]  {1}  {2} GB  ({3})" -f $d.Number, $d.FriendlyName, [math]::Round($d.Size / 1GB), $d.BusType) }
$pick = Read-Host "`nNummer der SD-Karte"
$disk = $disks | Where-Object { "$($_.Number)" -eq $pick.Trim() } | Select-Object -First 1
if (-not $disk) { Write-Host "Ungueltige Nummer. Es wurde nichts veraendert." -ForegroundColor Red; return }
$n = [int]$disk.Number

# 2) Einstellungen fuer den Pi
if (-not $Ssid) { $Ssid = Read-Host "WLAN-Name (leer lassen = spaeter auf der Verwaltungsseite einstellen)" }
$plain = ""
if ($Ssid) {
    $sec = Read-Host "WLAN-Passwort (leer = offenes Netz)" -AsSecureString
    $plain = [Runtime.InteropServices.Marshal]::PtrToStringAuto([Runtime.InteropServices.Marshal]::SecureStringToBSTR($sec))
}
$setup = @{ hostname = $HostName; ssid = $Ssid; password = $plain; country = $Country.ToUpper(); room = $Room }
if ($Server) { $setup.server = $Server }
if ($BoardToken) { $setup.token = $BoardToken }

Write-Host ""
Write-Host ("ACHTUNG: '{0}' ({1} GB) wird komplett geloescht." -f $disk.FriendlyName, [math]::Round($disk.Size / 1GB)) -ForegroundColor Yellow
if ((Read-Host "Zum Bestaetigen JA eintippen") -ne 'JA') { Write-Host "Abgebrochen. Es wurde nichts veraendert."; return }

# 3) Image laden
$gz = Join-Path $env:TEMP 'ida-station.img.gz'
$reuse = (Test-Path $gz) -and ((Get-Item $gz).LastWriteTime -gt (Get-Date).AddHours(-1)) -and ((Get-Item $gz).Length -gt 100MB)
if ($reuse) { Write-Host "`nBenutze das eben geladene Image." }
else { Write-Host "`nLade das Image ..."; & curl.exe -L --fail -# -o $gz $Url }
if ((-not $reuse -and $LASTEXITCODE -ne 0) -or -not (Test-Path $gz)) { Write-Host "Download fehlgeschlagen (gibt es das Image schon? Release pi-latest)." -ForegroundColor Red; return }

# 4) Schreiben
try {
    $d = Get-Disk -Number $n   # noch einmal pruefen
    if ($d.IsSystem -or $d.IsBoot -or $d.BusType -notin @('USB', 'SD', 'MMC')) { throw "Laufwerk $n ist keine SD-Karte." }
    # Karte leeren: diskpart "clean" entfernt auch Laufwerke, die Windows sonst vor dem Schreiben schuetzt
    $dp = Join-Path $env:TEMP 'ida-diskpart.txt'
    "select disk $n`r`nattributes disk clear readonly noerr`r`nonline disk noerr`r`nclean`r`nrescan`r`n" | Set-Content -Path $dp -Encoding ASCII
    & mountvol.exe /N | Out-Null     # Windows soll waehrend des Schreibens keine neuen Laufwerke einbinden
    $dpOut = & diskpart.exe /s $dp 2>&1
    Remove-Item $dp -ErrorAction SilentlyContinue
    if ($LASTEXITCODE -ne 0 -or ($dpOut -join ' ') -match 'Fehler|error') { Write-Host ($dpOut -join "`n") -ForegroundColor DarkGray }
    if ($LASTEXITCODE -ne 0) { throw "diskpart konnte die Karte nicht leeren." }
    Start-Sleep -Seconds 2

    $in = [IO.File]::OpenRead($gz)
    $gs = New-Object IO.Compression.GZipStream($in, [IO.Compression.CompressionMode]::Decompress)
    $out = [IdaRaw]::Open("\\.\PhysicalDrive$n")
    $pos = 0L
    $buf = New-Object byte[] 4194304
    $last = Get-Date
    $mbr = $null   # erster Sektor (Partitionstabelle) wird erst am Ende geschrieben, sonst bindet Windows Laufwerke ein und sperrt den Rest
    try {
        while ($true) {
            $got = 0
            while ($got -lt $buf.Length) { $r = $gs.Read($buf, $got, $buf.Length - $got); if ($r -le 0) { break }; $got += $r }
            if ($got -eq 0) { break }
            $w = [int]([math]::Ceiling($got / 512.0) * 512)
            if ($w -gt $got) { [Array]::Clear($buf, $got, $w - $got) }
            if ($pos -eq 0) { $mbr = New-Object byte[] 512; [Array]::Copy($buf, 0, $mbr, 0, 512); [Array]::Clear($buf, 0, 512) }
            try { $out.Write($buf, 0, $w) } catch { throw "Schreiben bei $([math]::Round($pos / 1MB)) MB fehlgeschlagen: $($_.Exception.Message)" }
            $pos += $w
            if (((Get-Date) - $last).TotalSeconds -ge 1) {
                $last = Get-Date
                Write-Progress -Activity "Schreibe auf die SD-Karte" -PercentComplete ([math]::Min(99, [math]::Floor($in.Position * 100 / $in.Length)))
            }
            if ($got -lt $buf.Length) { break }
        }
        if ($mbr) { $out.Seek(0, [IO.SeekOrigin]::Begin) | Out-Null; $out.Write($mbr, 0, 512) }
        $out.Flush($true)
    } finally { $out.Dispose(); $gs.Dispose(); $in.Dispose() }
    Write-Progress -Activity "Schreibe auf die SD-Karte" -Completed
    & mountvol.exe /E | Out-Null     # Automount wieder an, damit die Boot-Partition erscheint

    # 5) Einstellungen auf die Boot-Partition
    Write-Host "Lege die Einstellungen auf die Karte ..."
    Update-Disk -Number $n -ErrorAction SilentlyContinue
    Start-Sleep -Seconds 3
    $part = $null
    for ($i = 0; $i -lt 20 -and -not $part; $i++) {
        $part = Get-Partition -DiskNumber $n -ErrorAction SilentlyContinue | Where-Object { $_.PartitionNumber -eq 1 } | Select-Object -First 1
        if (-not $part) { Start-Sleep -Seconds 1 }
    }
    if (-not $part) { throw 'Boot-Partition der Karte nicht gefunden' }
    if (-not $part.DriveLetter) { Add-PartitionAccessPath -DiskNumber $n -PartitionNumber 1 -AssignDriveLetter; $part = Get-Partition -DiskNumber $n -PartitionNumber 1 }
    $letter = $part.DriveLetter
    if (-not $letter) { throw 'Boot-Partition hat keinen Laufwerksbuchstaben' }
    [IO.File]::WriteAllText("${letter}:\ida-setup.json", ($setup | ConvertTo-Json -Compress), (New-Object Text.UTF8Encoding $false))
    Start-Sleep -Seconds 1
    Set-Disk -Number $n -IsOffline $true -ErrorAction SilentlyContinue
    Write-Host "`nFertig. Karte entfernen, in den Pi stecken, Display und Strom anschliessen." -ForegroundColor Green
    Write-Host "Nach 1-2 Minuten zeigt das Display die Uhr und die Adresse der Verwaltungsseite (http://$HostName.local:8081)."
    Remove-Item $gz -ErrorAction SilentlyContinue
} catch {
    Write-Host "Fehler: $($_.Exception.Message)" -ForegroundColor Red
    Write-Host "Das geladene Image bleibt 1 Stunde liegen, ein neuer Versuch laedt es nicht noch einmal." -ForegroundColor Yellow
}
& mountvol.exe /E | Out-Null
