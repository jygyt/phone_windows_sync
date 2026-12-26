param(
  [ValidateSet('zip', 'nsis', 'both')]
  [string]$PackageFormat = 'zip',
  [string]$UpdateBaseUrl = '',
  [string]$AppSlug = '',
  [switch]$AllowHttpUpdate,
  [switch]$Publish,
  [ValidateSet('beta', 'stable')]
  [string]$Channel = 'beta',
  [Nullable[bool]]$UpdateEnabled = $null,
  [switch]$ForceUpdate,
  [Nullable[int]]$MinSupportedCode = $null,
  [string]$Changelog = '',
  [string]$ChangelogFile = '',
  [switch]$SkipTests
)

$ErrorActionPreference = 'Stop'

function Read-DotEnvFile {
  param([string]$Path)
  $map = @{}
  if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
    return $map
  }
  $lines = [IO.File]::ReadAllLines($Path, [System.Text.Encoding]::UTF8)
  foreach ($rawLine in $lines) {
    $line = $rawLine.Trim()
    if (-not $line -or $line.StartsWith('#')) { continue }
    $eqIndex = $line.IndexOf('=')
    if ($eqIndex -le 0) { continue }
    $key = $line.Substring(0, $eqIndex).Trim()
    $val = $line.Substring($eqIndex + 1).Trim()
    if ($val.Length -ge 2) {
      if (($val.StartsWith('"') -and $val.EndsWith('"')) -or
          ($val.StartsWith("'") -and $val.EndsWith("'"))) {
        $val = $val.Substring(1, $val.Length - 2)
      }
    }
    $map[$key] = $val
  }
  return $map
}

function Resolve-Setting {
  param(
    [string]$ParamValue,
    [string]$EnvName,
    [hashtable]$DotEnv,
    [string]$DefaultValue = ''
  )
  if (-not [string]::IsNullOrWhiteSpace($ParamValue)) {
    return $ParamValue.Trim()
  }
  $envVal = [Environment]::GetEnvironmentVariable($EnvName)
  if (-not [string]::IsNullOrWhiteSpace($envVal)) {
    return $envVal.Trim()
  }
  if ($DotEnv.ContainsKey($EnvName) -and -not [string]::IsNullOrWhiteSpace([string]$DotEnv[$EnvName])) {
    return ([string]$DotEnv[$EnvName]).Trim()
  }
  return $DefaultValue
}

function Get-SemverVersionCode {
  param([string]$Version)
  $core = ($Version.Trim().TrimStart('v', 'V') -split '[-+]')[0]
  $parts = $core -split '\.'
  $major = if ($parts.Length -ge 1) { [int]$parts[0] } else { 0 }
  $minor = if ($parts.Length -ge 2) { [int]$parts[1] } else { 0 }
  $patch = if ($parts.Length -ge 3) { [int]$parts[2] } else { 0 }
  return ($major * 10000 + $minor * 100 + $patch)
}

if ($null -ne $MinSupportedCode -and $MinSupportedCode -le 0) {
  throw "MinSupportedCode must be a positive integer, got: $MinSupportedCode"
}

$dotEnvPath = Join-Path $PSScriptRoot '.env.publish'
$dotEnv = Read-DotEnvFile -Path $dotEnvPath

$UpdateBaseUrl = Resolve-Setting -ParamValue $UpdateBaseUrl -EnvName 'FEISHU_SYNC_UPDATE_BASE_URL' -DotEnv $dotEnv
$AppSlug = Resolve-Setting -ParamValue $AppSlug -EnvName 'FEISHU_SYNC_UPDATE_APP_SLUG' -DotEnv $dotEnv -DefaultValue 'feishu-sync-admin'
$PublishUrl = Resolve-Setting -ParamValue '' -EnvName 'FEISHU_SYNC_PUBLISH_URL' -DotEnv $dotEnv -DefaultValue $UpdateBaseUrl
$PublishToken = Resolve-Setting -ParamValue '' -EnvName 'FEISHU_SYNC_PUBLISH_TOKEN' -DotEnv $dotEnv

if ($AppSlug -notmatch '^[a-zA-Z0-9_-]+$') {
  throw "Invalid AppSlug '$AppSlug'. Expected only letters, digits, '_', or '-'."
}

if ($ChangelogFile) {
  if ($Changelog) { throw 'Specify either -Changelog or -ChangelogFile, not both.' }
  if (-not (Test-Path -LiteralPath $ChangelogFile -PathType Leaf)) {
    throw "Changelog file not found: $ChangelogFile"
  }
  $Changelog = [IO.File]::ReadAllText((Resolve-Path -LiteralPath $ChangelogFile).Path, [System.Text.Encoding]::UTF8)
}

if ($Publish) {
  if ([string]::IsNullOrWhiteSpace($PublishUrl)) {
    throw 'Publish requires FEISHU_SYNC_PUBLISH_URL or FEISHU_SYNC_UPDATE_BASE_URL (or -UpdateBaseUrl).'
  }
  if ([string]::IsNullOrWhiteSpace($PublishToken)) {
    throw 'Publish requires FEISHU_SYNC_PUBLISH_TOKEN in environment or .env.publish.'
  }
  if (-not $AllowHttpUpdate -and -not $PublishUrl.StartsWith('https://', [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Refusing insecure publish URL '$PublishUrl'. Use https:// or pass -AllowHttpUpdate for local testing."
  }
}

if (Test-Path 'C:\Program1\nvm\v22.19.0') {
  $env:PATH = "C:\Program1\nvm\v22.19.0;$env:PATH"
}

# Inject compile-time defaults into Rust build
if (-not [string]::IsNullOrWhiteSpace($UpdateBaseUrl)) {
  $env:FEISHU_SYNC_UPDATE_BASE_URL = $UpdateBaseUrl
}
$env:FEISHU_SYNC_UPDATE_APP_SLUG = $AppSlug
if ($AllowHttpUpdate) {
  $env:FEISHU_SYNC_ALLOW_HTTP_UPDATE = 'true'
} else {
  $env:FEISHU_SYNC_ALLOW_HTTP_UPDATE = 'false'
}

Push-Location $PSScriptRoot
try {
  $cargoToml = Get-Content -LiteralPath 'src-tauri\Cargo.toml' -Raw -Encoding UTF8
  if ($cargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
    throw 'Missing version in src-tauri\Cargo.toml'
  }
  $version = $Matches[1]
  $versionCode = Get-SemverVersionCode -Version $version
  Write-Host "Building Feishu Sync Admin v$version (versionCode=$versionCode, slug=$AppSlug)"

  npx tsc --noEmit
  if ($LASTEXITCODE -ne 0) { throw 'TypeScript check failed' }

  npm run build
  if ($LASTEXITCODE -ne 0) { throw 'Frontend Vite build failed' }

  Push-Location 'src-tauri'
  try {
    if (-not $SkipTests) {
      cargo test
      if ($LASTEXITCODE -ne 0) { throw 'Rust test suite failed' }
    }
    cargo build --release --bins
    if ($LASTEXITCODE -ne 0) { throw 'Rust release build failed' }
  } finally {
    Pop-Location
  }

  $releaseDir = Join-Path $PSScriptRoot 'release'
  New-Item -ItemType Directory -Force -Path $releaseDir | Out-Null

  $mainBinSrc = Join-Path $PSScriptRoot 'src-tauri\target\release\feishu-sync-client.exe'
  $hookBinSrc = Join-Path $PSScriptRoot 'src-tauri\target\release\agy-feishu-hook.exe'
  $mainBinDst = Join-Path $releaseDir 'FeishuSyncAdmin.exe'
  $hookBinDst = Join-Path $releaseDir 'agy-feishu-hook.exe'

  Copy-Item -LiteralPath $mainBinSrc -Destination $mainBinDst -Force
  Copy-Item -LiteralPath $hookBinSrc -Destination $hookBinDst -Force

  $artifactToPublish = $null

  if ($PackageFormat -eq 'zip' -or $PackageFormat -eq 'both') {
    $zipPath = Join-Path $releaseDir "FeishuSyncAdmin-$version-windows-x64.zip"
    if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
    $stageDir = Join-Path $releaseDir "_stage_$version"
    if (Test-Path -LiteralPath $stageDir) { Remove-Item -LiteralPath $stageDir -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $stageDir | Out-Null
    Copy-Item -LiteralPath $mainBinDst -Destination (Join-Path $stageDir 'FeishuSyncAdmin.exe') -Force
    Copy-Item -LiteralPath $hookBinDst -Destination (Join-Path $stageDir 'agy-feishu-hook.exe') -Force
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'README.md') -Destination (Join-Path $stageDir 'README.md') -Force
    Compress-Archive -Path (Join-Path $stageDir '*') -DestinationPath $zipPath -CompressionLevel Optimal -Force
    Remove-Item -LiteralPath $stageDir -Recurse -Force

    $zipSha = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $zipSize = (Get-Item -LiteralPath $zipPath).Length
    Write-Host "ZIP    $zipPath"
    Write-Host "SHA256 $zipSha"
    Write-Host "SIZE   $zipSize bytes"
    $artifactToPublish = $zipPath
  }

  if ($PackageFormat -eq 'nsis' -or $PackageFormat -eq 'both') {
    Write-Host 'Building Tauri NSIS installer (bundling agy-feishu-hook.exe)...'
    $nsisOverlayPath = Join-Path $releaseDir '_tauri_nsis_overlay.json'
    '{"bundle":{"resources":{"target/release/agy-feishu-hook.exe":"agy-feishu-hook.exe"}}}' |
      Set-Content -LiteralPath $nsisOverlayPath -Encoding UTF8
    try {
      npx --yes @tauri-apps/cli@2 build --bundles nsis --config $nsisOverlayPath
      if ($LASTEXITCODE -ne 0) { throw 'Tauri NSIS bundle build failed' }
    } finally {
      Remove-Item -LiteralPath $nsisOverlayPath -Force -ErrorAction SilentlyContinue
    }
    $nsisFound = Get-ChildItem -Path 'src-tauri\target\release\bundle\nsis' -Filter '*-setup.exe' -ErrorAction SilentlyContinue |
      Sort-Object LastWriteTime -Descending |
      Select-Object -First 1
    if (-not $nsisFound) {
      throw 'NSIS setup executable was not found under src-tauri\target\release\bundle\nsis'
    }
    $nsisDst = Join-Path $releaseDir "FeishuSyncAdmin-$version-windows-x64-setup.exe"
    Copy-Item -LiteralPath $nsisFound.FullName -Destination $nsisDst -Force
    $nsisSha = (Get-FileHash -LiteralPath $nsisDst -Algorithm SHA256).Hash.ToLowerInvariant()
    $nsisSize = (Get-Item -LiteralPath $nsisDst).Length
    Write-Host "NSIS   $nsisDst"
    Write-Host "SHA256 $nsisSha"
    Write-Host "SIZE   $nsisSize bytes"
    if ($PackageFormat -eq 'nsis' -or -not $artifactToPublish) {
      $artifactToPublish = $nsisDst
    }
  }

  if ($Publish) {
    if (-not $artifactToPublish -or -not (Test-Path -LiteralPath $artifactToPublish -PathType Leaf)) {
      throw 'No packaged release artifact available to publish.'
    }
    $localSha256 = (Get-FileHash -LiteralPath $artifactToPublish -Algorithm SHA256).Hash.ToLowerInvariant()

    Add-Type -AssemblyName System.Net.Http
    if ([System.Net.ServicePointManager]::SecurityProtocol -ne [System.Net.SecurityProtocolType]::SystemDefault) {
      [System.Net.ServicePointManager]::SecurityProtocol = `
        [System.Net.ServicePointManager]::SecurityProtocol -bor [System.Net.SecurityProtocolType]::Tls12
    }

    $endpoint = "$($PublishUrl.TrimEnd('/'))/api/publish/software/$AppSlug/releases"
    Write-Host "Publishing $(Split-Path -Leaf $artifactToPublish) to $endpoint ..."

    $httpClient = $null
    $multipart = $null
    $fileStream = $null
    $fileContent = $null
    $response = $null
    try {
      $httpClient = New-Object System.Net.Http.HttpClient
      $httpClient.Timeout = [TimeSpan]::FromMinutes(10)
      $httpClient.DefaultRequestHeaders.Authorization = `
        New-Object System.Net.Http.Headers.AuthenticationHeaderValue('Bearer', $PublishToken)

      $multipart = New-Object System.Net.Http.MultipartFormDataContent

      $fields = New-Object 'System.Collections.Generic.List[object]'
      $fields.Add(@('channel', $Channel))
      if ($null -ne $UpdateEnabled) {
        $fields.Add(@('updateEnabled', $(if ($UpdateEnabled) { 'true' } else { 'false' })))
      }
      $fields.Add(@('forceUpdate', $(if ($ForceUpdate) { 'true' } else { 'false' })))
      if ($null -ne $MinSupportedCode) {
        $fields.Add(@('minSupportedCode', [string]$MinSupportedCode))
      }
      if (-not [string]::IsNullOrEmpty($Changelog)) {
        $fields.Add(@('changelog', $Changelog))
      }
      $fields.Add(@('version', $version))
      $fields.Add(@('versionCode', [string]$versionCode))
      $fields.Add(@('platform', 'windows'))
      $fields.Add(@('arch', 'x64'))

      foreach ($pair in $fields) {
        $strContent = New-Object System.Net.Http.StringContent([string]$pair[1], [System.Text.Encoding]::UTF8)
        $disposition = New-Object System.Net.Http.Headers.ContentDispositionHeaderValue('form-data')
        $disposition.Name = '"' + [string]$pair[0] + '"'
        $strContent.Headers.ContentDisposition = $disposition
        $multipart.Add($strContent)
      }

      $fileStream = [System.IO.File]::OpenRead($artifactToPublish)
      $fileContent = New-Object System.Net.Http.StreamContent($fileStream)
      $fileContent.Headers.ContentType = `
        [System.Net.Http.Headers.MediaTypeHeaderValue]::Parse('application/octet-stream')
      $fileName = [System.IO.Path]::GetFileName($artifactToPublish)
      $fileDisposition = New-Object System.Net.Http.Headers.ContentDispositionHeaderValue('form-data')
      $fileDisposition.Name = '"file"'
      $fileDisposition.FileName = '"' + $fileName + '"'
      $fileContent.Headers.ContentDisposition = $fileDisposition
      $multipart.Add($fileContent)

      $response = $httpClient.PostAsync($endpoint, $multipart).GetAwaiter().GetResult()
      $body = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()

      if (-not $response.IsSuccessStatusCode) {
        throw "Publish failed (HTTP $([int]$response.StatusCode) $($response.ReasonPhrase)): $body"
      }

      $json = $body | ConvertFrom-Json
      if ($null -eq $json -or $json.code -ne 0) {
        throw "Publish API returned non-zero code: $body"
      }

      $remoteSha256 = if ($null -ne $json.data -and $null -ne $json.data.sha256) {
        ([string]$json.data.sha256).ToLowerInvariant()
      } else { '' }
      if ($remoteSha256 -ne $localSha256) {
        throw "Published SHA-256 mismatch! Local: $localSha256, Server: $remoteSha256"
      }

      Write-Host 'PUBLISH OK'
      Write-Host "  Release ID    : $($json.data.id)"
      Write-Host "  Version       : $($json.data.version) ($($json.data.versionCode))"
      Write-Host "  Channel       : $($json.data.channel)"
      Write-Host "  UpdateEnabled : $($json.data.updateEnabled)"
      Write-Host "  SHA256        : $remoteSha256 (verified)"
    } finally {
      if ($null -ne $response) { $response.Dispose() }
      if ($null -ne $multipart) { $multipart.Dispose() }
      if ($null -ne $fileContent) { $fileContent.Dispose() }
      if ($null -ne $fileStream) { $fileStream.Dispose() }
      if ($null -ne $httpClient) { $httpClient.Dispose() }
    }
  }
} finally {
  Pop-Location
}
