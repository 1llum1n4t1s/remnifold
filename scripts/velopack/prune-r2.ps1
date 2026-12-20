# R2 の velopack/ から旧版の成果物を清掃する（保持するのは現行版と直前の 1 版まで）。
#
# publish-r2.ps1 が配信（releases.<channel>.json の配置）を終えた後に呼ぶ。単独でも使える（-DryRun は削除計画の表示だけ）。
# 安全側の設計: 次のいずれかなら何も削除せず失敗する（呼び出し側の publish-r2.ps1 は警告にとどめ、配信は成功のまま）。
# - 一覧の取得に失敗した、velopack/ に manifest（releases.<channel>.json）が 1 つも無い。
# - manifest・assets.<channel>.json・RELEASES* の取得または形式の検査に失敗した、
#   それらが参照するファイルが一覧に無い。
# 削除しないもの:
# - 版番号（x.y.z）を含まない固定名（Setup・AppImage・Portable・manifest など。毎回上書きされる最新の入口）。
# - 全チャネルの manifest・assets・RELEASES が参照するファイル（ある OS だけ配信が遅れていても、その版は残る）。
# - 一覧にある版のうち新しい 2 世代（現行版と直前の 1 版）の成果物。
# - 直近 24 時間（-RecentHours）以内に書かれた、または更新時刻が分からないオブジェクト（並行する別の配信が、
#   nupkg を置いてから manifest を置くまでの途中でも、その nupkg を消さない）。
# -CurrentVersion を渡すと、その版が新しい 2 世代に入らない場合は何も削除せず失敗する。
# - 凍結した strict 経路の署名済み bootstrap（版が 1.0.32 以下。docs/agents/standalone-app-installation.md）。
# velopack/ の外（厳格な install 用の releases/ など）には触れない。
# 認証と接続先は publish-r2.ps1 と同じ（R2 の S3 互換 API。API トークンなら同じ導出で S3 の鍵になる）。値は出力しない。
[CmdletBinding()]
param(
    [string] $AccountId = $(if ($env:CLOUDFLARE_ACCOUNT_ID) { $env:CLOUDFLARE_ACCOUNT_ID } else { '10901bfadbf1005164774a7350082985' }),
    [string] $Bucket = 'remnifold-updates',
    [string] $Prefix = 'velopack',
    [string] $AccessKeyId = $env:R2_RELEASE_ACCESS_KEY_ID,
    [string] $SecretAccessKey = $env:R2_RELEASE_SECRET_ACCESS_KEY,
    [string] $ApiToken = $env:CLOUDFLARE_API_TOKEN,
    # 今回配信した版（x.y.z）。指定した場合、新しい 2 世代に入らなければ何も削除せず失敗する（古い版の配信による誤清掃を防ぐ）。
    [string] $CurrentVersion,
    # この時間以内に書かれたオブジェクトは削除しない（並行する別の配信の途中状態を守る）。
    [int] $RecentHours = 24,
    # 削除計画の表示だけを行い、削除しない。
    [switch] $DryRun
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$KeepVersionCount = 2
$FrozenStrictMaxVersion = [version]'1.0.32'
$SecretsPath = 'D:\Dev\Secret\secrets.json'
$EmptyHash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([byte[]]::new(0))).ToLowerInvariant()

function Get-NameVersion([string] $Name) {
    $match = [regex]::Match($Name, '\d+\.\d+\.\d+')
    if ($match.Success) { return [version] $match.Value }
    return $null
}

# 旧版として削除するファイル名を返す。$Names は prefix 直下のファイル名、$Referenced は manifest などが参照する名前。
function Get-KeepVersion([string[]] $Names) {
    return @($Names | ForEach-Object { Get-NameVersion $_ } | Where-Object { $null -ne $_ } |
        Sort-Object -Unique -Descending | Select-Object -First $KeepVersionCount)
}

# $Recent は、直近に書かれた（または更新時刻が分からない）ため削除しない名前。別の版の配信が並行して進んでいても、
# manifest を置く前の新しい nupkg を消さないための保護（版と manifest の参照だけでは、その途中の状態を守れない）。
function Select-StaleName([string[]] $Names, [string[]] $Referenced, [string[]] $Recent = @()) {
    $versions = Get-KeepVersion $Names
    $stale = foreach ($name in $Names) {
        $version = Get-NameVersion $name
        if ($null -eq $version) { continue }
        if ($Referenced -contains $name) { continue }
        if ($Recent -contains $name) { continue }
        if ($versions -contains $version) { continue }
        if ($name -like 'remnifold-bootstrap-*' -and $version -le $FrozenStrictMaxVersion) { continue }
        $name
    }
    return @($stale)
}

function New-ListRequest([hashtable] $Query, [hashtable] $Credentials) {
    $region = 'auto'
    $canonicalPath = "/$Bucket"
    $uriBase = "https://$AccountId.r2.cloudflarestorage.com"
    [string[]] $names = $Query.Keys
    [Array]::Sort($names, [StringComparer]::Ordinal)
    $canonicalQuery = ($names | ForEach-Object { [uri]::EscapeDataString($_) + '=' + [uri]::EscapeDataString([string] $Query[$_]) }) -join '&'
    $uri = [uri] "$uriBase$canonicalPath`?$canonicalQuery"
    $timestamp = [DateTime]::UtcNow.ToString('yyyyMMddTHHmmssZ', [Globalization.CultureInfo]::InvariantCulture)
    $date = $timestamp.Substring(0, 8)
    $scope = "$date/$region/s3/aws4_request"
    $signedHeaders = 'host;x-amz-content-sha256;x-amz-date'
    $canonical = @('GET', $canonicalPath, $canonicalQuery, "host:$($uri.Authority)", "x-amz-content-sha256:$EmptyHash",
        "x-amz-date:$timestamp", '', $signedHeaders, $EmptyHash) -join "`n"
    $canonicalHash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($canonical))).ToLowerInvariant()
    $key = Get-R2DistributionHmac ([Text.Encoding]::UTF8.GetBytes("AWS4$($Credentials.SecretAccessKey)")) $date
    foreach ($part in $region, 's3', 'aws4_request') { $key = Get-R2DistributionHmac $key $part }
    $signature = [Convert]::ToHexString((Get-R2DistributionHmac $key ("AWS4-HMAC-SHA256`n$timestamp`n$scope`n$canonicalHash"))).ToLowerInvariant()
    $request = [Net.Http.HttpRequestMessage]::new([Net.Http.HttpMethod]::Get, $uri)
    $null = $request.Headers.TryAddWithoutValidation('host', $uri.Authority)
    $null = $request.Headers.TryAddWithoutValidation('x-amz-date', $timestamp)
    $null = $request.Headers.TryAddWithoutValidation('x-amz-content-sha256', $EmptyHash)
    $null = $request.Headers.TryAddWithoutValidation('Authorization',
        "AWS4-HMAC-SHA256 Credential=$($Credentials.AccessKeyId)/$scope, SignedHeaders=$signedHeaders, Signature=$signature")
    return $request
}

function Invoke-R2Text($Client, [Net.Http.HttpRequestMessage] $Request, [string] $Phase) {
    try {
        $response = Send-R2DistributionRequest -Client $Client -Request $Request -Phase $Phase
        try {
            return [pscustomobject]@{ Status = [int] $response.StatusCode; Text = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult() }
        } finally { $response.Dispose() }
    } finally { $Request.Dispose() }
}

# velopack/ 直下の全オブジェクト（キーの prefix を除いた名前とサイズ）を返す。
function Get-PrefixObject($Client, [hashtable] $Credentials) {
    $objects = [Collections.Generic.List[object]]::new()
    $token = ''
    do {
        $query = @{ 'list-type' = '2'; 'prefix' = "$Prefix/"; 'max-keys' = '1000' }
        if ($token) { $query['continuation-token'] = $token }
        $result = Invoke-R2Text $Client (New-ListRequest $query $Credentials) 'list'
        if ($result.Status -ne 200) { throw "Listing $Prefix/ failed (HTTP $($result.Status))." }
        $document = [xml] $result.Text
        $listing = $document.ListBucketResult
        foreach ($entry in @($listing.Contents)) {
            if ($null -eq $entry) { continue }
            # 更新時刻が無い・解釈できないものは $null（削除しない側に倒す）。
            $modified = $null
            try {
                $parsed = [DateTimeOffset]::MinValue
                if ([DateTimeOffset]::TryParse([string] $entry.LastModified, [Globalization.CultureInfo]::InvariantCulture,
                        [Globalization.DateTimeStyles]::AssumeUniversal, [ref] $parsed)) { $modified = $parsed }
            } catch { $modified = $null }
            $objects.Add([pscustomobject]@{ Name = ([string] $entry.Key).Substring($Prefix.Length + 1); Size = [long] $entry.Size; Modified = $modified })
        }
        $token = if ([string] $listing.IsTruncated -eq 'true') { [string] $listing.NextContinuationToken } else { '' }
        if ([string] $listing.IsTruncated -eq 'true' -and -not $token) { throw 'The listing is truncated without a continuation token.' }
    } while ($token)
    return $objects.ToArray()
}

function Get-ObjectText($Client, [hashtable] $Credentials, [string] $Name) {
    $address = [Kagayoi.R2.Transfer]::ObjectAddress($AccountId, $Bucket, "$Prefix/$Name")
    $request = New-R2DistributionRequest -Method GET -Uri $address.Uri -CanonicalPath $address.Path -PayloadHash $EmptyHash -Credentials $Credentials
    $result = Invoke-R2Text $Client $request 'read'
    if ($result.Status -ne 200) { throw "Reading $Prefix/$Name failed (HTTP $($result.Status))." }
    return $result.Text.TrimStart([char] 0xFEFF)
}

function Assert-SafeName($Name, [string] $Source) {
    if ($Name -isnot [string] -or $Name -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]*$') { throw "$Source references an unexpected file name." }
}

# 全チャネルの manifest・assets・RELEASES が参照するファイル名を集める。形式が想定外なら失敗する。
function Get-ReferencedName($Client, [hashtable] $Credentials, [string[]] $Names) {
    $manifests = @($Names | Where-Object { $_ -match '^releases\.[a-z0-9-]+\.json$' })
    if ($manifests.Count -eq 0) { throw "No releases.<channel>.json under $Prefix/." }
    $referenced = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($name in $manifests) {
        $feed = Get-ObjectText $Client $Credentials $name | ConvertFrom-Json
        $assets = if ($feed -is [pscustomobject] -and $feed.PSObject.Properties['Assets']) { @($feed.Assets) } else { $null }
        if ($null -eq $assets -or $assets.Count -eq 0) { throw "$name has no Assets." }
        foreach ($asset in $assets) {
            $file = if ($asset -is [pscustomobject] -and $asset.PSObject.Properties['FileName']) { $asset.FileName } else { $null }
            Assert-SafeName $file $name
            $null = $referenced.Add($file)
        }
    }
    foreach ($name in @($Names | Where-Object { $_ -match '^assets\.[a-z0-9-]+\.json$' })) {
        $assets = @(Get-ObjectText $Client $Credentials $name | ConvertFrom-Json)
        foreach ($asset in $assets) {
            $file = if ($asset -is [pscustomobject] -and $asset.PSObject.Properties['RelativeFileName']) { $asset.RelativeFileName } else { $null }
            Assert-SafeName $file $name
            $null = $referenced.Add($file)
        }
    }
    foreach ($name in @($Names | Where-Object { $_ -match '^RELEASES(-[a-z0-9-]+)?$' })) {
        foreach ($line in (Get-ObjectText $Client $Credentials $name) -split "`r?`n") {
            if (-not $line.Trim()) { continue }
            if ($line -notmatch '^\s*[0-9A-Fa-f]{40}\s+(\S+)\s+\d+\s*$') { throw "$name has an unexpected line." }
            Assert-SafeName $Matches[1] $name
            $null = $referenced.Add($Matches[1])
        }
    }
    foreach ($file in $referenced) {
        if ($Names -notcontains $file) { throw "A manifest references $file, which is not under $Prefix/." }
    }
    return @($referenced)
}

if ($AccountId -notmatch '^[a-f0-9]{32}$' -or $Bucket -notmatch '^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$' -or $Prefix -notmatch '^[a-z0-9-]+$') {
    throw 'Invalid account, bucket or prefix.'
}
. (Join-Path $PSScriptRoot 'R2Distribution.Common.ps1')
if (-not (($AccessKeyId -and $SecretAccessKey) -or $ApiToken)) {
    if (-not (Test-Path -LiteralPath $SecretsPath)) { throw 'No R2 credentials are set and the local secrets file was not found.' }
    $secrets = Get-Content -LiteralPath $SecretsPath -Raw | ConvertFrom-Json
    if (-not $secrets.cloudflare.api_token) { throw 'secrets.json has no cloudflare.api_token.' }
    $ApiToken = $secrets.cloudflare.api_token
}

$client = New-R2DistributionClient
try {
    $credentials = Get-R2DistributionCredentials -Client $client -AccountId $AccountId -ApiToken $ApiToken -AccessKeyId $AccessKeyId -SecretAccessKey $SecretAccessKey
    $objects = @(Get-PrefixObject $client $credentials)
    # prefix 直下の名前だけを対象にする（入れ子のキーは触らない）。
    $names = @($objects | Where-Object { $_.Name -and $_.Name -notmatch '/' } | ForEach-Object { $_.Name })
    if ($CurrentVersion) {
        if ($CurrentVersion -notmatch '^\d+\.\d+\.\d+$') { throw "Unexpected current version: $CurrentVersion" }
        if ((Get-KeepVersion $names) -notcontains [version] $CurrentVersion) {
            throw "Version $CurrentVersion is not among the newest $KeepVersionCount versions under $Prefix/; nothing was deleted."
        }
    }
    $referenced = @(Get-ReferencedName $client $credentials $names)
    $cutoff = [DateTimeOffset]::UtcNow.AddHours(-$RecentHours)
    $recent = @($objects | Where-Object { $_.Name -and $_.Name -notmatch '/' -and ($null -eq $_.Modified -or $_.Modified -gt $cutoff) } |
        ForEach-Object { $_.Name })
    $stale = @(Select-StaleName $names $referenced $recent)
    $sizes = @{}
    foreach ($object in $objects) { $sizes[$object.Name] = $object.Size }
    $staleBytes = [long] 0
    foreach ($name in $stale) { $staleBytes += $sizes[$name] }
    Write-Host ("R2 cleanup: {0} object(s) under {1}/, {2} referenced by a manifest, {3} stale ({4:N1} MB)." -f $names.Count, $Prefix, $referenced.Count, $stale.Count, ($staleBytes / 1MB))
    foreach ($name in $stale) { Write-Host "  stale $Prefix/$name" }
    if ($DryRun -or $stale.Count -eq 0) { return }
    $deleted = 0
    $failed = 0
    foreach ($name in $stale) {
        $address = [Kagayoi.R2.Transfer]::ObjectAddress($AccountId, $Bucket, "$Prefix/$name")
        $request = New-R2DistributionRequest -Method DELETE -Uri $address.Uri -CanonicalPath $address.Path -PayloadHash $EmptyHash -Credentials $credentials
        try {
            $result = Invoke-R2Text $client $request 'delete'
            if ($result.Status -in 200, 204, 404) { $deleted++ } else { $failed++; Write-Warning "Could not delete $Prefix/$name (HTTP $($result.Status))." }
        } catch { $failed++; Write-Warning "Could not delete $Prefix/${name}: $($_.Exception.Message)" }
    }
    Write-Host "R2 cleanup: deleted $deleted, failed $failed."
    if ($failed -gt 0 -and $deleted -eq 0) { throw 'Every deletion failed; check the credentials permissions.' }
} finally {
    $client.Dispose()
}
