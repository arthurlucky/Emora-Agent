# install.ps1 — Installer EMORA (Rust binary) untuk Windows
# Pakai: irm https://raw.githubusercontent.com/arthurlucky/Emora-Agent/main/emora-rs/install.ps1 | iex
$ErrorActionPreference = "Stop"
$Repo = "arthurlucky/Emora-Agent"
$Version = if ($env:EMORA_VERSION) { $env:EMORA_VERSION } else { "latest" }
$Asset = "emora-windows-x86_64.zip"
$InstallDir = if ($env:EMORA_INSTALL_DIR) { $env:EMORA_INSTALL_DIR } else { "$env:LOCALAPPDATA\Programs\emora" }
$BaseUrl = if ($Version -eq "latest") { "https://github.com/$Repo/releases/latest/download" } else { "https://github.com/$Repo/releases/download/$Version" }

Write-Host "EMORA (Rust) installer: $Asset ($Version) -> $InstallDir\emora.exe"
$Tmp = New-Item -ItemType Directory -Force (Join-Path $env:TEMP "emora-install-$PID")
try {
    Invoke-WebRequest "$BaseUrl/$Asset" -OutFile "$Tmp\$Asset"
    Invoke-WebRequest "$BaseUrl/$Asset.sha256" -OutFile "$Tmp\$Asset.sha256"
    $Expected = ((Get-Content "$Tmp\$Asset.sha256") -split '\s+')[0].ToLower()
    $Actual = (Get-FileHash "$Tmp\$Asset" -Algorithm SHA256).Hash.ToLower()
    if ($Expected -ne $Actual) { throw "Checksum tidak cocok: $Actual != $Expected" }
    Expand-Archive "$Tmp\$Asset" -DestinationPath $Tmp -Force
    New-Item -ItemType Directory -Force $InstallDir | Out-Null
    Copy-Item "$Tmp\emora.exe" "$InstallDir\emora.exe" -Force
    Write-Host "Terpasang: $InstallDir\emora.exe"
    if ($env:PATH -notlike "*$InstallDir*") {
        Write-Host "Tambahkan $InstallDir ke PATH agar perintah 'emora' dikenal."
    }
} catch {
    Write-Host "Gagal: $_"
    Write-Host "Rilis binary mungkin belum dibuat. Build dari source: cargo build --release di folder emora-rs."
    exit 1
} finally {
    Remove-Item -Recurse -Force $Tmp -ErrorAction SilentlyContinue
}
