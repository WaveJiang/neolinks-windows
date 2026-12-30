# Build and test from any working directory. Use -DebugBuild for development.
param(
    [switch]$DebugBuild,
    [switch]$UpdateDev
)

$ErrorActionPreference = 'Stop'
$local = Join-Path $PSScriptRoot '.workbuddy/toolchain'
$previous = @{}
foreach ($name in 'Path','CARGO_HOME','RUSTFLAGS','CARGO_TARGET_DIR') {
    $previous[$name] = [Environment]::GetEnvironmentVariable($name)
}
Push-Location -LiteralPath $PSScriptRoot
try {
    # A local SDK is optional. A clean checkout uses the tools on PATH.
    if (Test-Path -LiteralPath "$local/rust/bin/cargo.exe") {
        $env:CARGO_HOME = "$local/cargo"
        $env:Path = "$local/rust/bin;$env:Path"
    }
    $version = rustc -vV
    if ($LASTEXITCODE) { throw 'Could not determine the Rust host toolchain' }
    if ($version -match '^host: x86_64-pc-windows-gnu$') {
        if (Test-Path -LiteralPath "$local/llvm-mingw/bin/x86_64-w64-mingw32-clang.exe") {
            $env:Path = "$local/llvm-mingw/bin;$env:Path"
        }
        # Let Clang handle response files when paths contain spaces.
        $env:RUSTFLAGS = '-C linker=x86_64-w64-mingw32-clang.exe -C link-self-contained=yes'
    }
    $env:CARGO_TARGET_DIR = Join-Path $PSScriptRoot 'target'
    $cargoArgs = @('--locked')
    if ($DebugBuild) {
        $buildDir = 'debug'
        $out = Join-Path $PSScriptRoot 'outputs/NeoLinks-Windows-Debug'
    } else {
        $cargoArgs += '--release'
        $buildDir = 'release'
        $out = Join-Path $PSScriptRoot 'outputs/NeoLinks-Windows'
    }
    cargo test @cargoArgs
    if ($LASTEXITCODE) { throw 'Viewer tests failed' }
    cargo build @cargoArgs
    if ($LASTEXITCODE) { throw 'Viewer build failed' }

    New-Item -ItemType Directory -Path $out -Force | Out-Null
    Copy-Item -LiteralPath "target/$buildDir/neolinks.exe" -Destination "$out/NeoLinks.exe" -Force
    Copy-Item -LiteralPath 'LICENSE','BRAND.md','THIRD_PARTY_NOTICES.txt' -Destination $out -Force
    if ($UpdateDev) {
        $dev = Join-Path $env:LOCALAPPDATA 'NeoLinksDev/NeoLinks.exe'
        if (Test-Path -LiteralPath $dev) {
            Copy-Item -LiteralPath "$out/NeoLinks.exe" -Destination $dev -Force
        }
    }
    Write-Output "$out/NeoLinks.exe"
} finally {
    Pop-Location
    foreach ($name in $previous.Keys) {
        [Environment]::SetEnvironmentVariable($name, $previous[$name])
    }
}
