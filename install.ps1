# W-Clock: one-command installer for Windows x64.
# Usage: irm https://github.com/Baho73/w-clock/releases/latest/download/install.ps1 | iex
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$base = 'https://github.com/Baho73/w-clock/releases/latest/download'
if ($env:WCLOCK_INSTALL_DIR) { $installDir = $env:WCLOCK_INSTALL_DIR } else { $installDir = Join-Path $env:LOCALAPPDATA 'Programs\W-Clock' }
$exe = Join-Path $installDir 'w-clock.exe'
$tmp = Join-Path ([IO.Path]::GetTempPath()) ('wclock-install-' + [Guid]::NewGuid().ToString('N'))

try {
    if (-not [Environment]::Is64BitOperatingSystem) { throw 'W-Clock requires 64-bit Windows.' }
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    New-Item -ItemType Directory -Path $tmp -Force | Out-Null
    $download = Join-Path $tmp 'w-clock.exe'
    $sums = Join-Path $tmp 'SHA256SUMS.txt'

    Write-Host 'Downloading W-Clock...'
    Invoke-WebRequest -UseBasicParsing -Uri "$base/w-clock.exe" -OutFile $download
    Invoke-WebRequest -UseBasicParsing -Uri "$base/SHA256SUMS.txt" -OutFile $sums

    $line = Get-Content -LiteralPath $sums | Where-Object { $_ -match '(?i)(^|\s)w-clock\.exe$' } | Select-Object -First 1
    if (-not $line) { throw 'No w-clock.exe entry in SHA256SUMS.txt.' }
    $expected = ($line.Trim() -split '\s+')[0].ToUpperInvariant()
    $actual = (Get-FileHash -LiteralPath $download -Algorithm SHA256).Hash.ToUpperInvariant()
    if ($actual -ne $expected) { throw 'Downloaded w-clock.exe failed its SHA-256 check.' }

    if (@(Get-Process -Name 'w-clock' -ErrorAction SilentlyContinue).Count -gt 0) {
        throw 'W-Clock is already running. Close it and run this command again.'
    }

    New-Item -ItemType Directory -Path $installDir -Force | Out-Null
    Copy-Item -LiteralPath $download -Destination $exe -Force

    $shell = New-Object -ComObject WScript.Shell
    $desktop = [Environment]::GetFolderPath('Desktop')
    $programs = [Environment]::GetFolderPath('Programs')
    foreach ($folder in @($desktop, $programs)) {
        if ($folder -and (Test-Path -LiteralPath $folder)) {
            $link = $shell.CreateShortcut((Join-Path $folder 'W-Clock.lnk'))
            $link.TargetPath = $exe
            $link.WorkingDirectory = $installDir
            $link.IconLocation = "$exe,0"
            $link.Description = 'W-Clock'
            $link.Save()
        }
    }

    Write-Host "W-Clock installed: $exe"
    if (-not $env:WCLOCK_NO_LAUNCH) { Start-Process -FilePath $exe }
} finally {
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
