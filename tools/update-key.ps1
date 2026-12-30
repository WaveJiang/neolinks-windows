#requires -Version 7.4
# The update key authenticates release metadata. It is not an Authenticode certificate.
using namespace System.Security.Cryptography
param(
    [Parameter(Mandatory)][ValidateSet('Init','Backup','Restore','Manifest')][string]$Action,
    [string]$BackupFile,
    [string]$Installer,
    [switch]$AllowUnsigned
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$privateFile = Join-Path $env:LOCALAPPDATA 'NeoLinksDev/Signing/windows-update-v1.dpapi'
$publicFile = Join-Path $root 'assets/update-public-key.hex'
$scope = [DataProtectionScope]::CurrentUser

function Write-NewKeyFile([string]$Path, [byte[]]$Bytes) {
    $stream = [IO.File]::Open($Path, 'CreateNew', 'Write', 'None')
    try { $stream.Write($Bytes, 0, $Bytes.Length) } finally { $stream.Dispose() }
}

function Read-BackupPassword {
    $secret = Read-Host 'Backup password (at least 16 characters)' -AsSecureString
    try {
        if ($secret.Length -lt 16) { throw 'Use a long, unique backup password.' }
        $ptr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secret)
        try {
            $chars = [char[]]::new($secret.Length)
            [Runtime.InteropServices.Marshal]::Copy($ptr, $chars, 0, $chars.Length)
            return ,$chars
        } finally { [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($ptr) }
    } finally { $secret.Dispose() }
}

if ($Action -in 'Backup','Restore') {
    if (!$BackupFile) { throw 'Specify -BackupFile outside the project.' }
    $backup = [IO.Path]::GetFullPath($BackupFile, $PWD.Path)
    if ($backup.StartsWith("$root\", [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Do not store a key backup in the project.'
    }
}
if ($Action -in 'Init','Restore' -and (Test-Path -LiteralPath $privateFile)) {
    throw 'An update key already exists. It will not be replaced.'
}
if ($Action -eq 'Init' -and (Test-Path -LiteralPath $publicFile)) {
    throw 'A public key is already pinned. Restore its private key instead.'
}

$key = [ECDsaCng]::new(256)
$raw = $password = $confirm = $null
try {
    $used = 0
    if ($Action -eq 'Restore') {
        $password = Read-BackupPassword
        $key.ImportEncryptedPkcs8PrivateKey($password, [IO.File]::ReadAllBytes($backup), [ref]$used)
    } elseif ($Action -ne 'Init') {
        $raw = [ProtectedData]::Unprotect([IO.File]::ReadAllBytes($privateFile), $null, $scope)
        $key.ImportPkcs8PrivateKey($raw, [ref]$used)
    }
    $public = [Convert]::ToHexString($key.Key.Export([CngKeyBlobFormat]::EccPublicBlob)).ToLowerInvariant()
    if ($public.Length -ne 144 -or !$public.StartsWith('4543533120000000')) { throw 'Expected a P-256 public key.' }
    if ($Action -ne 'Init' -and $public -cne [IO.File]::ReadAllText($publicFile).Trim()) {
        throw 'This update key does not match the public key pinned by the viewer.'
    }
    if ($Action -in 'Init','Restore') {
        $raw = $key.ExportPkcs8PrivateKey()
        $protected = [ProtectedData]::Protect($raw, $null, $scope)
        [void][IO.Directory]::CreateDirectory((Split-Path -Parent $privateFile))
        Write-NewKeyFile $privateFile $protected
        if ($Action -eq 'Init') {
            Write-NewKeyFile $publicFile ([Text.Encoding]::ASCII.GetBytes("$public`n"))
        }
        Write-Output "Encrypted update key saved to $privateFile"
    } elseif ($Action -eq 'Backup') {
        $password = Read-BackupPassword
        $confirm = Read-BackupPassword
        if (![Linq.Enumerable]::SequenceEqual[char]($password, $confirm)) { throw 'Passwords differ.' }
        $pbe = [PbeParameters]::new([PbeEncryptionAlgorithm]::Aes256Cbc, [HashAlgorithmName]::SHA256, 600000)
        $encrypted = $key.ExportEncryptedPkcs8PrivateKey($password, $pbe)
        $check = [ECDsa]::Create()
        try {
            $check.ImportEncryptedPkcs8PrivateKey($password, $encrypted, [ref]$used)
            if ([Convert]::ToHexString($check.ExportSubjectPublicKeyInfo()) -cne [Convert]::ToHexString($key.ExportSubjectPublicKeyInfo())) {
                throw 'Backup verification failed.'
            }
            Write-NewKeyFile $backup $encrypted
            Write-Output 'Encrypted backup verified and written.'
        } finally { $check.Dispose() }
    } else {
        if (!$Installer) { throw 'Specify -Installer with the exact published setup EXE.' }
        $file = Get-Item -LiteralPath $Installer
        if ($file.Name -cnotmatch '^NeoLinks-Windows-Setup-x64-((?:0|[1-9][0-9]{0,4})\.(?:0|[1-9][0-9]{0,4})\.(?:0|[1-9][0-9]{0,4}))\.exe$') {
            throw 'Expected a versioned NeoLinks Windows x64 installer.'
        }
        $version = $Matches[1]
        if ($file.Length -lt 1 -or $file.Length -gt 64MB -or $file.VersionInfo.ProductVersion -ne $version) {
            throw 'Invalid installer size or product version.'
        }
        $signature = Get-AuthenticodeSignature -LiteralPath $file.FullName
        if ($signature.Status -eq 'Valid' -and $signature.TimeStamperCertificate) { $policy = 'signed' }
        elseif ($AllowUnsigned -and $signature.Status -eq 'NotSigned') { $policy = 'preview' }
        else { throw 'A trusted, timestamped installer is required. Use -AllowUnsigned only for an unsigned preview.' }
        $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $file.FullName).Hash.ToLowerInvariant()
        $body = "neolinks-windows-x64-v1 $version $($file.Length) $hash $policy"
        $sig = $key.SignData([Text.Encoding]::ASCII.GetBytes($body), [HashAlgorithmName]::SHA256,
            [DSASignatureFormat]::IeeeP1363FixedFieldConcatenation)
        $manifest = Join-Path $root 'outputs/windows-x64.txt'
        [void][IO.Directory]::CreateDirectory((Split-Path -Parent $manifest))
        [IO.File]::WriteAllText($manifest, "$body`n$([Convert]::ToHexString($sig).ToLowerInvariant())`n", [Text.Encoding]::ASCII)
        Write-Output "Review before copying to docs/windows-x64.txt: $manifest"
    }
} finally {
    foreach ($data in $raw,$password,$confirm) { if ($null -ne $data) { [Array]::Clear($data, 0, $data.Length) } }
    $key.Dispose()
}
