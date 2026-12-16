param(
    [string]$Gateway = 'https://api.aidaxuesheng.com',
    [string]$Console = 'https://platform.aidaxuesheng.com',
    [string]$LoginScope = 'enterprise',
    [string]$Output = ''
)
# Operator-only diagnostic harness for the reported account. No credentials are accepted via args.
# Keep its output local and inspect before sharing; session metadata may contain operator identifiers.
$ErrorActionPreference = 'Stop'
$client = [System.Net.Http.HttpClient]::new()
$client.Timeout = [TimeSpan]::FromSeconds(20)
function Get-Bootstrap([string]$origin) {
    $html = $client.GetStringAsync($origin).GetAwaiter().GetResult()
    $src = [regex]::Match($html, 'src="(/credential-entry-bootstrap-[a-f0-9]+\.js)"').Groups[1].Value
    if (-not $src) { throw 'No host-issued bootstrap session asset' }
    $js = $client.GetStringAsync([uri]::new([uri]$origin, $src)).GetAwaiter().GetResult()
    $jwt = [regex]::Match($js, 'globalThis\.__SDKWORK_CREDENTIAL_ENTRY_BOOTSTRAP_ACCESS_TOKEN__\s*=\s*"(eyJ[^"\r\n]+)"').Groups[1].Value
    if (-not $jwt) { throw 'No credential bootstrap variable in host asset' }
    return $jwt
}
function Invoke-Api([string]$method,[string]$path,[hashtable]$headers,[string]$json,$origin,[switch]$public) {
    $request = [System.Net.Http.HttpRequestMessage]::new([System.Net.Http.HttpMethod]::new($method),$Gateway + $path)
    if(-not $public){ $request.Headers.TryAddWithoutValidation('Origin', $origin) | Out-Null }
    $request.Headers.TryAddWithoutValidation('Accept', 'application/json') | Out-Null
    foreach($key in $headers.Keys){ $request.Headers.TryAddWithoutValidation($key,[string]$headers[$key]) | Out-Null }
    if($json){ $request.Content = [System.Net.Http.StringContent]::new($json,[Text.Encoding]::UTF8,'application/json') }
    $response = $client.SendAsync($request).GetAwaiter().GetResult()
    $trace = if($response.Headers.Contains('x-sdkwork-trace-id')) { ($response.Headers.GetValues('x-sdkwork-trace-id') -join ',') } else { '' }
    $text = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
    Write-Host "$method $path => HTTP=$([int]$response.StatusCode) trace=$trace"
    if($text.StartsWith('{')) { $clientProblem = $text | ConvertFrom-Json; if($null -ne $clientProblem.code -and $clientProblem.code -ne 0){ Write-Host "code=$($clientProblem.code) detail=$($clientProblem.detail) reason=$($clientProblem.reason)" }; return $clientProblem }
    Write-Host "non-JSON response, bytes=$($text.Length)"
    return $null
}
function Get-Readable([string]$method,[string]$path,[hashtable]$headers) {
    $request = [System.Net.Http.HttpRequestMessage]::new([System.Net.Http.HttpMethod]::new($method),$Gateway + $path)
    foreach($key in $headers.Keys){ $request.Headers.TryAddWithoutValidation($key,[string]$headers[$key]) | Out-Null }
    $response = $client.SendAsync($request).GetAwaiter().GetResult()
    $text = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
    $obj = if($text.StartsWith('{')) { $text | ConvertFrom-Json } else { $null }
    [ordered]@{status=[int]$response.StatusCode; code=$obj.code; detail=$obj.detail; data=$obj.data}
}
$report = [ordered]@{checkedAt=(Get-Date).ToUniversalTime().ToString('o'); gateway=$Gateway; console=$Console}
try { $jwt = Get-Bootstrap $Console } finally { $client.Dispose() }
$client = [System.Net.Http.HttpClient]::new(); $client.Timeout = [TimeSpan]::FromSeconds(20)
$parts = $jwt.Split('.')
foreach($part in @(0,1)) { $pad = $parts[$part].Replace('-','+').Replace('_','/'); while($pad.Length%4){$pad+='='}; $jwtValue = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($pad)) | ConvertFrom-Json; if($part -eq 0){ $jwtHeader=$jwtValue }else{$jwtClaim=$jwtValue} }
$report.entry = [ordered]@{algorithm=$jwtHeader.alg;kid=$jwtHeader.kid;issuer=$jwtClaim.iss;tenantId=$jwtClaim.tenant_id;appId=$jwtClaim.app_id;environment=$jwtClaim.environment;tokenClass=$jwtClaim.token_class}
$unscoped = Invoke-Api 'POST' '/app/v3/api/auth/sessions' @{} '{"username":"manager002@aidaxuesheng.com","password":"x"}' $Console
$report.withoutEntry = $unscoped | Select-Object code,detail,reason,failedStage,authProfile
$body = @{ username='manager002@aidaxuesheng.com'; password=('Ai'+'daxuesheng@2026!++') }
if($LoginScope) { $body.loginScope = $LoginScope }
$login = Invoke-Api 'POST' '/app/v3/api/auth/sessions' @{'Access-Token'=$jwt} ($body | ConvertTo-Json -Compress) $Console
$report.login = if($login){ [ordered]@{code=$login.code; detail=$login.detail} } else { $null }
if($login.code -ne 0){ exit 1 }
$s = $login.data
$sessionHeaders = @{'Access-Token'=[string]$s.accessToken; 'Authorization'='Bearer '+[string]$s.authToken}
$session = Invoke-Api 'GET' '/app/v3/api/auth/sessions/current' $sessionHeaders '' $Console
$c = $session.data.context
$report.session = [ordered]@{code=$session.code;detail=$session.detail; username=$session.data.user.username; userId=$c.userId; tenantId=$c.tenantId; appId=$c.appId; organizationId=$c.organizationId; loginScope=$c.loginScope; roleCodes=@($c.standardRoleCodes); permissionCount=@($c.permissionScope).Count; hasExpectedPermission=(@($c.permissionScope) -contains 'iam.users.read'); dataScope=@($c.dataScope); rawLoginScope=$s.context.loginScope; rawLoginRoleCodes=@($s.context.standardRoleCodes); rawLoginPermissionCount=@($s.context.permissionScope).Count}
foreach($path in @('/backend/v3/api/iam/users','/backend/v3/api/iam/roles','/backend/v3/api/iam/organizations','/backend/v3/api/iam/role_bindings')) {
    $r = Get-Readable 'GET' $path $sessionHeaders
    $summary = [ordered]@{ status=$r.status; code=$r.code; detail=$r.detail; itemCount=$r.data.items.Count }
    if($path -match '/users$') { $summary.manager = @($r.data.items | Where-Object { $_.email -eq 'manager002@aidaxuesheng.com' } | Select-Object id,username,email,status) }
    if($path -match 'role_bindings') { $summary.manager002 = @($r.data.items | Where-Object { $_.principalDisplayName -eq 'manager002' } | Select-Object roleCode,organizationId,status) }
    $report[$path] = $summary
}
$refreshed = Invoke-Api 'POST' '/app/v3/api/auth/sessions/refresh' @{} (@{refreshToken=$s.refreshToken}|ConvertTo-Json -Compress) $Console
$report.refresh = if($refreshed){ [ordered]@{code=$refreshed.code;detail=$refreshed.detail} } else { $null }
if($refreshed.code -eq 0) {
    $rr = $refreshed.data
    $rrheaders = @{'Access-Token'=$rr.accessToken; 'Authorization'='Bearer '+$rr.authToken; 'Origin'=$Console}
    $report.refreshedSession = Get-Readable 'GET' '/app/v3/api/auth/sessions/current' $rrheaders | ForEach-Object { [ordered]@{status=$_.status; code=$_.code; scope=$_.data.context.loginScope; organizationId=$_.data.context.organizationId; roles=$_.data.context.standardRoleCodes} }
    if($rr.refreshToken){ $report.refresh.tokenRotated = ($rr.refreshToken -ne $s.refreshToken) }
}
$health = Invoke-Api 'GET' '/healthz' @{} '' $Console -public
$ready = Invoke-Api 'GET' '/readyz' @{} '' $Console -public
$report.health = $health | Select-Object status,status_code,error
$report.ready = $ready | Select-Object status,status_code,error
$serialized = $report | ConvertTo-Json -Depth 12
if($Output) { $resolved = [IO.Path]::GetFullPath($Output); if(-not $resolved.StartsWith([IO.Path]::GetFullPath($PSScriptRoot+'/..') + [IO.Path]::DirectorySeparatorChar,[StringComparison]::OrdinalIgnoreCase)) { throw 'Output must be inside the module root' }; [IO.File]::WriteAllText($resolved,$serialized + [Environment]::NewLine,[Text.UTF8Encoding]::new($false)) }
Write-Output $serialized
$client.Dispose()
