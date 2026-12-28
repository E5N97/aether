# Builds the Aether installer: the release host first, then aether-setup.exe with that host
# embedded, copied to dist\Aether-Setup-<version>.exe.
#   powershell -NoProfile -ExecutionPolicy Bypass -File host\installer\build.ps1 [-TargetDir target]
# -HostExe: embed this host (a signed one, say) instead of building it.
param([string]$TargetDir = 'target', [string]$HostExe)
$ErrorActionPreference = 'Stop'
$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
Push-Location $root
$flags = $env:RUSTFLAGS
try {
    # Panic messages name source files: leave the builder's home folder out of the published exe.
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    if ($cargoHome -notmatch ' ') { $env:RUSTFLAGS = "$flags --remap-path-prefix=$cargoHome=cargo".Trim() }
    if (-not $HostExe) {
        cargo build --release -p aether-host --target-dir $TargetDir
        if ($LASTEXITCODE) { throw 'building aether-host failed' }
        $HostExe = Join-Path $TargetDir 'release\aether-host.exe'
    }
    $env:AETHER_HOST_EXE = (Resolve-Path $HostExe).Path
    cargo build --release -p aether-setup --target-dir $TargetDir
    if ($LASTEXITCODE) { throw 'building aether-setup failed' }
    $version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
    New-Item -ItemType Directory -Force dist | Out-Null
    $out = Join-Path dist "Aether-Setup-$version.exe"
    Copy-Item (Join-Path $TargetDir 'release\aether-setup.exe') $out -Force
    $mb = [math]::Round((Get-Item $out).Length / 1MB, 1)
    Write-Host "Built $out ($mb MB)"
} finally {
    $env:RUSTFLAGS = $flags
    Remove-Item Env:\AETHER_HOST_EXE -ErrorAction SilentlyContinue
    Pop-Location
}
