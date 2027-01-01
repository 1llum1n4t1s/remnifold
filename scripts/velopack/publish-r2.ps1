[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string] $PackagesDirectory,
    [string] $Channel = 'win',
    [string] $PackId = 'RemnifoldApp',
    [switch] $AllowOlderVersion,
    [switch] $DryRun
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$Bucket = 'remnifold-updates'
$Prefix = 'velopack'
$BaseUrl = "https://remnifold-updates.kagayoi.com/$Prefix"
$AccountId = if ($env:CLOUDFLARE_ACCOUNT_ID) { $env:CLOUDFLARE_ACCOUNT_ID } else { '10901bfadbf1005164774a7350082985' }
$SecretsPath = 'D:\Dev\Secret\secrets.json'

if (![IO.Path]::IsPathFullyQualified($PackagesDirectory)) { throw 'Specify an absolute path to the packages directory.' }
if ($Channel -notmatch '^[a-z0-9-]+$') { throw 'Channel must be lowercase alphanumeric (and hyphens).' }
$packagesRoot = Get-Item -LiteralPath $PackagesDirectory -Force
if (!$packagesRoot.PSIsContainer) { throw 'The packages path must be a directory.' }
$files = @(Get-ChildItem -LiteralPath $packagesRoot.FullName -File -Force)
foreach ($required in "releases.$Channel.json") {
    if ($files.Name -notcontains $required) { throw "Missing required file: $required" }
}
if (!($files | Where-Object { $_.Name -like "$PackId-*full.nupkg" })) { throw 'Missing the full nupkg.' }

function Get-Order([IO.FileInfo]$File) {
    if ($File.Name -like 'releases.*.json') { return 3 }
    if ($File.Name -like 'RELEASES*') { return 2 }
    if ($File.Name -like 'assets.*.json') { return 1 }
    return 0
}
function Test-Immutable([IO.FileInfo]$File) {
    return $File.Extension -eq '.nupkg' -or $File.Name -match '\d+\.\d+\.\d+'
}
$ordered = @($files | Sort-Object @{ Expression = { Get-Order $_ } }, Name)

function Get-FeedMaxVersion($Feed) {
    $versions = @($Feed.Assets | Where-Object { $_.PackageId -eq $PackId -and $_.Version } |
        ForEach-Object { [System.Management.Automation.SemanticVersion]::Parse([string] $_.Version) })
    if ($versions.Count -eq 0) { return $null }
    return ($versions | Sort-Object | Select-Object -Last 1)
}
function Assert-NotOlderThanPublished {
    $local = Get-FeedMaxVersion (Get-Content -LiteralPath (Join-Path $packagesRoot.FullName "releases.$Channel.json") -Raw | ConvertFrom-Json)
    if ($null -eq $local) { throw "releases.$Channel.json has no $PackId asset." }
    $uri = "$BaseUrl/releases.$Channel.json"
    try {
        $response = Invoke-WebRequest -Uri $uri -Headers @{ 'Cache-Control' = 'no-cache' } -SkipHttpErrorCheck -TimeoutSec 60
    } catch {
        if ($DryRun) { Write-Warning "Could not read the published feed; skipping the rollback check: $($_.Exception.Message)"; return }
        throw "Could not read the published feed to check for a rollback: $($_.Exception.Message)"
    }
    if ($response.StatusCode -eq 404) { Write-Host "No published $Channel feed yet; first publication."; return }
    if ($response.StatusCode -ne 200) {
        if ($DryRun) { Write-Warning "Published feed returned HTTP $($response.StatusCode); skipping the rollback check."; return }
        throw "Published feed returned HTTP $($response.StatusCode); cannot check for a rollback."
    }
    $published = Get-FeedMaxVersion ($response.Content | ConvertFrom-Json)
    if ($null -ne $published -and $local -lt $published) {
        if ($AllowOlderVersion) { Write-Warning "Publishing $local although $published is already published (-AllowOlderVersion)."; return }
        throw "Refusing to publish ${local}: the published $Channel feed is already at ${published}. Use -AllowOlderVersion only for an intentional rollback."
    }
    Write-Host "Version check passed ($local, published: $(if ($null -eq $published) { 'none' } else { $published }))."
}
Assert-NotOlderThanPublished

if ($DryRun) {
    foreach ($file in $ordered) {
        $kind = if (Test-Immutable $file) { 'immutable' } else { 'replace' }
        Write-Host ("{0,-10} {1}/{2}" -f $kind, $Prefix, $file.Name)
    }
    return
}

. (Join-Path $PSScriptRoot 'R2Distribution.Common.ps1')
$accessKey = $env:R2_RELEASE_ACCESS_KEY_ID
$secretKey = $env:R2_RELEASE_SECRET_ACCESS_KEY
$apiToken = $env:CLOUDFLARE_API_TOKEN
if (-not (($accessKey -and $secretKey) -or $apiToken)) {
    if (-not (Test-Path -LiteralPath $SecretsPath)) { throw 'No R2 credentials are set and the local secrets file was not found.' }
    $secrets = Get-Content -LiteralPath $SecretsPath -Raw | ConvertFrom-Json
    if (-not $secrets.cloudflare.api_token) { throw 'secrets.json has no cloudflare.api_token.' }
    $apiToken = $secrets.cloudflare.api_token
}

function Test-TransientFailure([string]$Message) {
    if ($Message -cmatch '^Could not read the published feed to check for a rollback: ') { return $true }
    if ($Message -cmatch '^Published feed returned HTTP ([0-9]{3});') { return [int] $Matches[1] -ge 500 -or [int] $Matches[1] -in 408, 429 }
    if ($Message -cnotmatch '^R2 transfer stopped: phase=([a-z-]+) code=([a-z-]+)(?: httpStatus=([0-9]{3}))?$') { return $false }
    $phase = $Matches[1]
    $code = $Matches[2]
    $status = [int] $Matches[3]
    if ($code -in 'transport-failed', 'unknown-no-resend') { return $true }
    if ($code -eq 'http-rejected') { return $status -ge 500 -or $status -in 408, 429 }
    return $code -eq 'operation-failed' -and $phase -eq 'verify'
}
$retryDelays = 5, 15, 45
$retryLimit = [TimeSpan]::FromMinutes(10)

foreach ($file in $ordered) {
    $immutable = Test-Immutable $file
    $cacheControl = if ($immutable) { 'public, max-age=31536000, immutable' } else { 'no-cache, must-revalidate' }
    $contentType = switch ($file.Extension.ToLowerInvariant()) {
        '.json' { 'application/json'; break }
        '.exe' { 'application/vnd.microsoft.portable-executable'; break }
        default { if ($file.Name -like 'RELEASES*') { 'text/plain; charset=utf-8' } else { 'application/octet-stream' } }
    }
    Write-Host "  upload $Prefix/$($file.Name)"
    $arguments = @{
        AccountId = $AccountId; Bucket = $Bucket; FilePath = $file.FullName; Key = "$Prefix/$($file.Name)"
        ContentType = $contentType; CacheControl = $cacheControl; Immutable = $immutable
    }
    if ($accessKey -and $secretKey) {
        $arguments.AccessKeyId = $accessKey
        $arguments.SecretAccessKey = $secretKey
    } else {
        $arguments.ApiToken = $apiToken
    }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    for ($attempt = 0; ; $attempt++) {
        try {
            if ($attempt -gt 0 -and -not $immutable) { Assert-NotOlderThanPublished }
            $null = Publish-R2Object @arguments
            break
        } catch {
            if ($attempt -ge $retryDelays.Count -or -not (Test-TransientFailure $_.Exception.Message) -or
                $clock.Elapsed + [TimeSpan]::FromSeconds($retryDelays[$attempt]) -gt $retryLimit) { throw }
            Write-Warning "$($_.Exception.Message); retrying in $($retryDelays[$attempt]) seconds."
            Start-Sleep -Seconds $retryDelays[$attempt]
        }
    }
}
Write-Host "Published to $BaseUrl/"

if ($AllowOlderVersion) { Write-Host 'Skipping the old-version cleanup (-AllowOlderVersion).'; return }
try {
    $published = Get-FeedMaxVersion (Get-Content -LiteralPath (Join-Path $packagesRoot.FullName "releases.$Channel.json") -Raw | ConvertFrom-Json)
    & (Join-Path $PSScriptRoot 'prune-r2.ps1') -AccountId $AccountId -Bucket $Bucket -Prefix $Prefix `
        -AccessKeyId "$accessKey" -SecretAccessKey "$secretKey" -ApiToken "$apiToken" -CurrentVersion "$published"
} catch {
    Write-Warning "The old-version cleanup was skipped: $($_.Exception.Message)"
}
