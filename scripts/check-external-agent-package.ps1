#Requires -Version 7.0
[CmdletBinding()]
param([string]$FixtureRoot)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'build-support.ps1')
$repository = Split-Path -Parent $PSScriptRoot
if (-not $FixtureRoot) { $FixtureRoot = Join-Path $repository 'target/external-package-tests' }
$fixture = Assert-BuildPath (Join-Path $FixtureRoot ([Guid]::NewGuid().ToString('N'))) -Within $FixtureRoot
$source = Join-Path $fixture 'source with spaces'
foreach ($directory in @('scripts','installer','icons','frontend/public/brand','contracts/business-integration/v1','target/release')) {
    [IO.Directory]::CreateDirectory((Join-Path $source $directory)) | Out-Null
}
foreach ($name in @('package.ps1','build-pipeline.ps1','build-support.ps1','build-python.ps1','verification-plan.ps1','build-installer.ps1','verify-agent-release-pair.ps1','sign-artifact.ps1','sign-windows-artifact.ps1','repair-storage.ps1')) {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $name) -Destination (Join-Path $source "scripts/$name")
}
foreach ($name in @('himind-agent.nsi','generate-installer-assets.ps1')) {
    Copy-Item -LiteralPath (Join-Path $repository "installer/$name") -Destination (Join-Path $source "installer/$name")
}
Copy-Item -LiteralPath (Join-Path $repository 'contracts/business-integration/v1/catalog.schema.json') -Destination (Join-Path $source 'contracts/business-integration/v1/catalog.schema.json')
foreach ($file in @('icons/himind-app.png','icons/icon.ico','frontend/public/brand/himind-lockup-horizontal.png')) {
    Copy-Item -LiteralPath (Join-Path $repository $file) -Destination (Join-Path $source $file)
}
[IO.File]::WriteAllText((Join-Path $source 'Cargo.toml'), "[package]`nname = `"himind-agent`"`nversion = `"0.0.0`"`n")
# PE-shaped fixture inputs exercise the real packaging/subsystem gates. They are
# never launched. The optional VSIX is a small fixture, not an extension build.
foreach ($pair in @(@('himind-agent.exe',2),@('himind-agent-mcp.exe',3),@('himind-agent-launcher.exe',2),@('himind-agent-updater.exe',3))) {
    $bytes = [byte[]]::new(256)
    [BitConverter]::GetBytes([int]64).CopyTo($bytes,0x3c)
    [BitConverter]::GetBytes([int]0x4550).CopyTo($bytes,64)
    [BitConverter]::GetBytes([uint16]$pair[1]).CopyTo($bytes,156)
    [IO.File]::WriteAllBytes((Join-Path $source "target/release/$($pair[0])"),$bytes)
}
[IO.File]::WriteAllText((Join-Path $source 'scripts/build-vscode-extension.ps1'), @'
param([string]$OutputPath,[switch]$SkipDependencyInstall)
[IO.Directory]::CreateDirectory((Split-Path -Parent $OutputPath)) | Out-Null
[IO.File]::WriteAllText($OutputPath,'fixture optional VSIX')
$global:LASTEXITCODE=0
'@)
$oldLocation = Get-Location
$previousSigning = @{
    HIMIND_WINDOWS_CODE_SIGNING_CERT_THUMBPRINT = [Environment]::GetEnvironmentVariable('HIMIND_WINDOWS_CODE_SIGNING_CERT_THUMBPRINT', 'Process')
}
try {
    # PE-shaped placeholders cannot be Authenticode-signed. Keep this packaging
    # fixture independent of the caller's release certificate configuration.
    Remove-Item Env:HIMIND_WINDOWS_CODE_SIGNING_CERT_THUMBPRINT -ErrorAction SilentlyContinue
    & git init -q $source
    if ($LASTEXITCODE) { throw 'Fixture Git initialization failed' }
    & git -C $source add .
    & git -C $source -c user.name=HiMindFixture -c user.email=fixture@example.invalid commit -qm fixture
    if ($LASTEXITCODE) { throw 'Fixture commit failed' }
    $output = Join-Path $fixture 'output'
    & (Join-Path $source 'scripts/package.ps1') -Version '0.0.0' -OutputDirectory $output -SkipBuild | Out-Null
    $release = Join-Path $output '0.0.0'
    $archivePath = Join-Path $output 'himind-agent-update.zip'
    $archive = [IO.Compression.ZipFile]::OpenRead($archivePath)
    try {
        $names = @($archive.Entries.FullName | Sort-Object)
        $expected = @('himind-agent.exe','himind-agent-mcp.exe','himind-agent-launcher.exe','himind-agent-updater.exe','himind-ai.vsix' | Sort-Object)
        if (($names -join ',') -cne ($expected -join ',')) { throw 'Actual package has unexpected update entries' }
    } finally { $archive.Dispose() }
    if (Test-Path -LiteralPath (Join-Path $release 'resources/runtime')) { throw 'Portable package still bundles Runtime' }
    $portable = [IO.Compression.ZipFile]::OpenRead((Join-Path $output 'himind-agent-0.0.0-windows-x64.zip'))
    try {
        if (@($portable.Entries | Where-Object FullName -match '(^|[/\\])runtime([/\\]|$)').Count) { throw 'Portable archive still bundles Runtime' }
    } finally { $portable.Dispose() }
    $manifestPath = Join-Path $release 'manifest.json'
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    Assert-AgentRuntimePolicy $manifest.runtime_policy
    # Compile the real NSIS installer. It is never run and no registry/profile
    # changes are made. There is no Runtime release directory in this fixture.
    $installerLog = Join-Path $fixture 'installer-build.log'
    & (Join-Path $source 'scripts/build-installer.ps1') -ReleaseDirectory $release -OutputDirectory $release -Version '0.0.0' -VSCodeExtensionPath (Join-Path $release 'resources/vscode/himind-ai.vsix') *> $installerLog
    $installer = Join-Path $release 'himind-agent-0.0.0-setup.exe'
    if (-not (Test-Path -LiteralPath $installer -PathType Leaf)) { throw 'NSIS fixture did not produce an installer' }
    Copy-Item -LiteralPath $archivePath -Destination (Join-Path $release 'himind-agent-update.zip')
    Copy-Item -LiteralPath (Join-Path $output 'himind-agent-0.0.0-windows-x64.zip') -Destination $release
    $opensslCommand = Get-Command openssl -ErrorAction SilentlyContinue
    $openssl = if ($opensslCommand) { $opensslCommand.Source } else { Join-Path $env:ProgramFiles 'Git/usr/bin/openssl.exe' }
    $privateKey = Join-Path $fixture 'fixture-private.pem'
    $publicKey = Join-Path $fixture 'fixture-public.pem'
    & $openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out $privateKey 2> (Join-Path $fixture 'keygen.log')
    if ($LASTEXITCODE) { throw 'Fixture key generation failed' }
    & $openssl pkey -in $privateKey -pubout -out $publicKey
    if ($LASTEXITCODE) { throw 'Fixture public key generation failed' }
    $signaturePath = Join-Path $fixture 'signature.json'
    & (Join-Path $source 'scripts/sign-artifact.ps1') -ArtifactPath (Join-Path $release 'himind-agent-update.zip') -PrivateKeyPath $privateKey -KeyId fixture -OutputPath $signaturePath | Out-Null
    $signature = Get-Content -LiteralPath $signaturePath -Raw | ConvertFrom-Json
    Write-BuildJson (Join-Path $release 'himind-agent-update.json') @{
        product='himind-agent';version='0.0.0';file_name='himind-agent-update.zip';package_type='directory-zip';
        sha256=$signature.sha256;size_bytes=$signature.file_size;signature=$signature.signature;
        signature_algorithm=$signature.signature_algorithm;signature_key_id=$signature.signature_key_id
    }
    $verify = Join-Path $source 'scripts/verify-agent-release-pair.ps1'
    & $verify -ReleaseDirectory $release -Version '0.0.0' -RequireSignature -PublicKeyPath $publicKey | Out-Null
    $updateManifestPath = Join-Path $release 'himind-agent-update.json'
    $updateManifestBytes = [IO.File]::ReadAllBytes($updateManifestPath)
    try {
        $badSignature = Get-Content -LiteralPath $updateManifestPath -Raw | ConvertFrom-Json
        $badSignature.signature = [Convert]::ToBase64String([byte[]]::new(256))
        Write-BuildJson $updateManifestPath $badSignature
        $rejected = $false
        try { & $verify -ReleaseDirectory $release -Version '0.0.0' -RequireSignature -PublicKeyPath $publicKey | Out-Null } catch { $rejected = $_.Exception.Message -like '*signature verification failed*' }
        if (-not $rejected) { throw 'Invalid RSA-PSS signature was accepted' }
    } finally { [IO.File]::WriteAllBytes($updateManifestPath,$updateManifestBytes) }
    # An otherwise valid old receipt must fail explicitly before NSIS or release.
    $manifestBytes = [IO.File]::ReadAllBytes($manifestPath)
    try {
        $manifest.runtime_policy = $null
        Write-BuildJson $manifestPath $manifest
        $rejected = $false
        try { & $verify -ReleaseDirectory $release -Version '0.0.0' | Out-Null } catch { $rejected = $_.Exception.Message -like '*Unsupported Agent runtime policy*' }
        if (-not $rejected) { throw 'Legacy package receipt was accepted' }
    } finally { [IO.File]::WriteAllBytes($manifestPath,$manifestBytes) }
    # SHA and signature gates still fail closed after the Runtime retirement.
    $updatePath = Join-Path $release 'himind-agent-update.zip'
    [IO.File]::AppendAllText($updatePath,'corruption')
    $rejected = $false
    try { & $verify -ReleaseDirectory $release -Version '0.0.0' -RequireSignature -PublicKeyPath $publicKey | Out-Null } catch { $rejected = $true }
    if (-not $rejected) { throw 'Corrupt signed package was accepted' }
    $report = @{passed=$true;fixture=$fixture;checks=@('actual-portable-and-update-package-no-runtime','nsis-compiled-without-runtime-input','rsa-pss-release-pair-verified','invalid-signature-rejected','legacy-policy-rejected','tampered-package-rejected');fixture_binaries='PE-shaped inputs; never executed';fixture_vsix='placeholder; optional asset only';installer_executed=$false}
    Write-BuildJson (Join-Path $fixture 'report.json') $report
    $report | ConvertTo-Json -Depth 5
} finally {
    Exit-BuildEnvironment $previousSigning
    Set-Location $oldLocation
}
