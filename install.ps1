# install.ps1 — Install the `lu` compiler on Windows (PowerShell 5.1+ / PowerShell 7+).
#
# Quick install:
#   irm https://raw.githubusercontent.com/lu-lang-org/lu/main/install.ps1 | iex
#
# Options (via environment variables or parameters):
#   $env:LU_VERSION = "v0.51.0"   # Pin a specific release tag (default: latest)
#   $env:LU_PREFIX  = "C:\lu"     # Custom install directory (default: %USERPROFILE%\.lu)

[CmdletBinding()]
param(
    [string]$Version = $(if ($env:LU_VERSION) { $env:LU_VERSION } else { "latest" }),
    [string]$Prefix  = $(if ($env:LU_PREFIX)  { $env:LU_PREFIX }  else { Join-Path $env:USERPROFILE ".lu" }),
    [string]$Repo    = $(if ($env:LU_REPO)    { $env:LU_REPO }    else { "lu-lang-org/lu" })
)

$ErrorActionPreference = "Stop"

$Arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString().ToLowerInvariant()
switch ($Arch) {
    "x64"   { $Target = "windows-x86_64" }
    "arm64" { $Target = "windows-x86_64" } # Runs seamlessly on Windows 11 ARM64 emulation
    default { throw "Unsupported Windows architecture: $Arch" }
}

$Archive = "lu-$Target.zip"
if ($Version -eq "latest") {
    $BaseUrl = "https://github.com/$Repo/releases/latest/download"
} else {
    $BaseUrl = "https://github.com/$Repo/releases/download/$Version"
}

$BinDir = Join-Path $Prefix "bin"
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("lu-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null

try {
    $ZipPath = Join-Path $TmpDir $Archive
    $ChecksumsPath = Join-Path $TmpDir "checksums.txt"

    Write-Host "Downloading Lu ($Version) for $Target..."
    Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ZipPath -UseBasicParsing

    try {
        Invoke-WebRequest -Uri "$BaseUrl/checksums.txt" -OutFile $ChecksumsPath -UseBasicParsing
        $ExpectedLine = Get-Content $ChecksumsPath | Where-Object { $_ -match "\s+$([regex]::Escape($Archive))$" } | Select-Object -First 1
        if ($ExpectedLine) {
            $ExpectedHash = ($ExpectedLine -split "\s+")[0].ToLowerInvariant()
            $ActualHash = (Get-FileHash -Path $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($ExpectedHash -ne $ActualHash) {
                throw "SHA-256 mismatch for $Archive (expected $ExpectedHash, got $ActualHash)"
            }
            Write-Host "Verified SHA-256 checksum."
        }
    } catch {
        if ($_.Exception.Message -like "SHA-256 mismatch*") { throw }
    }

    Expand-Archive -Path $ZipPath -DestinationPath $BinDir -Force

    $LuExe = Join-Path $BinDir "lu.exe"
    if (-not (Test-Path $LuExe)) {
        throw "Archive did not contain lu.exe"
    }

    # Add BinDir to User PATH idempotently.
    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $Parts = if ($UserPath) { $UserPath -split ";" } else { @() }
    if ($Parts -notcontains $BinDir) {
        $NewPath = if ($UserPath) { "$BinDir;$UserPath" } else { $BinDir }
        [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
        $env:Path = "$BinDir;$env:Path"
        Write-Host "Added $BinDir to your User PATH (restart your terminal to pick it up globally)."
    }

    $Ver = & $LuExe --version
    Write-Host "Installed $Ver to $LuExe"
} finally {
    if (Test-Path $TmpDir) {
        Remove-Item -Recurse -Force $TmpDir
    }
}
