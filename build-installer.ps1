#requires -Version 7.4
# Unsigned developer builds reuse build.ps1 output. A signed build always rebuilds the release.
param(
    [string]$MakeNSIS = 'makensis.exe',
    [switch]$Sign,
    [string]$CertificateThumbprint,
    [string]$SignTool = 'signtool.exe'
)
$ErrorActionPreference = 'Stop'
if (!$Sign -and ($PSBoundParameters.ContainsKey('CertificateThumbprint') -or $PSBoundParameters.ContainsKey('SignTool'))) {
    throw 'Specify -Sign when providing signing options.'
}
$compiler = (Get-Command $MakeNSIS -CommandType Application -ErrorAction Stop).Source
Push-Location -LiteralPath $PSScriptRoot
try {
    $versionLine = Select-String -LiteralPath Cargo.toml -Pattern '^version = "(\d+\.\d+\.\d+)"$'
    if (!$versionLine) { throw 'Expected a numeric package version in Cargo.toml' }
    $version = $versionLine.Matches[0].Groups[1].Value
    $payload = 'outputs/NeoLinks-Windows'
    $files = @('NeoLinks.exe','LICENSE','BRAND.md','THIRD_PARTY_NOTICES.txt')
    $compilerArgs = @('/INPUTCHARSET','UTF8','/WX',"/DVERSION=$version")
    $stage = Join-Path $PSScriptRoot 'target/installer'
    New-Item -ItemType Directory -Force -Path $stage | Out-Null
    $dest = Join-Path $PSScriptRoot 'outputs'
    if ($Sign) {
        if ($CertificateThumbprint -notmatch '^[0-9a-fA-F]{40}$') { throw 'Supply -CertificateThumbprint for a signed build.' }
        $tool = (Get-Command $SignTool -CommandType Application -ErrorAction Stop).Source
        $signer = Join-Path $PSScriptRoot 'tools/sign-windows.ps1'
        $options = @{ SignTool=$tool; CertificateThumbprint=$CertificateThumbprint }
        & $signer @options -CheckOnly
        & "$PSScriptRoot/build.ps1"
        $dest = Join-Path $dest 'signed'
        $compilerArgs += @("/DSIGN_PWSH=$PSHOME\pwsh.exe", "/DSIGN_SCRIPT=$signer", "/DSIGN_TOOL=$tool", "/DSIGN_CERT=$CertificateThumbprint")
    }
    foreach ($file in $files) {
        if (!(Test-Path -LiteralPath "$payload/$file" -PathType Leaf)) {
            throw 'Missing release files. Run build.ps1 before packaging the installer.'
        }
        Copy-Item -LiteralPath "$payload/$file" -Destination $stage -Force
    }
    if ($Sign) { & $signer @options -Path "$stage/NeoLinks.exe" }
    python resources.py $stage
    if ($LASTEXITCODE) { throw 'Could not generate installer icon' }
    & $compiler @compilerArgs 'installer/NeoLinks.nsi'
    if ($LASTEXITCODE) { throw 'Installer compilation or uninstaller signing failed' }
    $setup = Join-Path $stage "NeoLinks-Windows-Setup-x64-$version.exe"
    $artifacts = @($setup)
    if ($Sign) { & $signer @options -Path $setup }
    # Both distribution forms must contain exactly the same tested executable.
    $zip = Join-Path $stage "NeoLinks-Windows-x64-$version.zip"
    $paths = $files | ForEach-Object { Join-Path $stage $_ }
    Compress-Archive -LiteralPath $paths -DestinationPath $zip -Force
    $artifacts += $zip
    New-Item -ItemType Directory -Force -Path $dest | Out-Null
    foreach ($artifact in $artifacts) {
        $name = Split-Path -Leaf $artifact
        $hash = (Get-FileHash -LiteralPath $artifact -Algorithm SHA256).Hash.ToLowerInvariant()
        Copy-Item -LiteralPath $artifact -Destination $dest -Force
        "$hash  $name" | Set-Content -LiteralPath "$dest/$name.sha256" -Encoding ascii
        Write-Output (Join-Path $dest $name)
    }
} finally {
    Pop-Location
}
