#requires -Version 7.4
# Authenticode only. The Windows provider (including a connected token) retains the private key.
[CmdletBinding(DefaultParameterSetName='Sign')]
param(
    [Parameter(Mandatory,ParameterSetName='Sign')][string]$Path,
    [Parameter(Mandatory,ParameterSetName='Check')][switch]$CheckOnly,
    [Parameter(Mandatory)][ValidatePattern('^[0-9A-Fa-f]{40}$')][string]$CertificateThumbprint,
    [string]$SignTool = 'signtool.exe'
)
$ErrorActionPreference = 'Stop'
$tool = (Get-Command $SignTool -CommandType Application -ErrorAction Stop).Source
$sdk = Get-AuthenticodeSignature -LiteralPath $tool
if ($sdk.Status -ne 'Valid' -or $sdk.SignerCertificate.Subject -notmatch '(^|, )O=Microsoft Corporation(,|$)') {
    throw 'Use Microsoft SignTool from a trusted Windows SDK.'
}
$cert = Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert |
    Where-Object { $_.Thumbprint -eq $CertificateThumbprint -and $_.HasPrivateKey }
$now = Get-Date
if (!$cert -or $cert.NotBefore -gt $now -or $cert.NotAfter -le $now -or !$cert.Verify()) {
    throw 'No valid trusted code signing certificate with private key in CurrentUser\My. Connect your token or install the certificate provider.'
}
if ($CheckOnly) { return }
$file = (Get-Item -LiteralPath $Path -ErrorAction Stop).FullName
# /sha1 selects a certificate by thumbprint. Both the file and RFC 3161 timestamp use SHA-256.
& $tool sign /s My /sha1 $CertificateThumbprint /fd SHA256 /tr 'http://timestamp.digicert.com' /td SHA256 /d 'NeoLinks Windows' $file
if ($LASTEXITCODE -ne 0) { throw 'Code signing or timestamping failed.' }
& $tool verify /pa /all /tw $file
if ($LASTEXITCODE -ne 0) { throw 'Windows signature verification failed.' }
$signature = Get-AuthenticodeSignature -LiteralPath $file
if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Thumbprint -ne $CertificateThumbprint -or !$signature.TimeStamperCertificate) {
    throw 'The signature does not match the intended publisher or lacks a trusted timestamp.'
}
