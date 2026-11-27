#Requires -Version 7.3
# Run repository scripts with the same interpreter and environment as verification.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$PSNativeCommandArgumentPassing = 'Standard'
$pythonArgs = $args
. (Join-Path $PSScriptRoot 'build-support.ps1')

if (-not $pythonArgs.Count) {
    throw 'Usage: pwsh -NoProfile -File scripts/run-python.ps1 <Python arguments>'
}
$python = Resolve-BuildPython -Repository (Split-Path -Parent $PSScriptRoot)
$previous = Enter-BuildPythonEnvironment -Executable $python.path
try {
    & $python.path @pythonArgs
    $code = $LASTEXITCODE
}
finally {
    Exit-BuildEnvironment $previous
}
exit $code
