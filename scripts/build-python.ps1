# Host CPython for Rust verification. Do not invoke Windows execution aliases or install tools.
# Keep discovery in sync with src/mission/host_python.rs. An installed uv runtime
# is usable without uv itself, including when only a patch directory exists.
function Get-UvPythonCandidates {
    param([Parameter(Mandatory)][string]$Directory)
    if (-not [IO.Path]::IsPathFullyQualified($Directory) -or -not [IO.Directory]::Exists($Directory)) { return }
    [IO.Path]::Combine($Directory, 'cpython-3.12-windows-x86_64-none', 'python.exe')
    $versions = foreach ($entry in (Get-ChildItem -LiteralPath $Directory -Directory -ErrorAction SilentlyContinue)) {
        if ($entry.Name -cmatch '^cpython-3\.12\.([0-9]{1,9})-windows-x86_64-none$') {
            [pscustomobject]@{ patch = [int]$Matches[1]; path = (Join-Path $entry.FullName 'python.exe') }
        }
    }
    $versions | Sort-Object patch -Descending | ForEach-Object path
}

function Resolve-BuildPythonPath {
    param([Parameter(Mandatory)][string]$Path)
    $Path = [IO.Path]::GetFullPath($Path)
    for ($hop = 0; $hop -lt 40; $hop++) {
        $prefix = [IO.Path]::GetPathRoot($Path)
        $elements = $Path.Substring($prefix.Length) -split '[\\/]'
        $followed = $false
        for ($index = 0; $index -lt $elements.Count; $index++) {
            if (-not $elements[$index]) { continue }
            $prefix = Join-Path $prefix $elements[$index]
            $item = Get-Item -LiteralPath $prefix -Force -ErrorAction Stop
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                $link = $item.ResolveLinkTarget($false)
                if ($link) {
                    $Path = $link.FullName
                    foreach ($remaining in ($elements | Select-Object -Skip ($index + 1))) {
                        $Path = Join-Path $Path $remaining
                    }
                    $Path = [IO.Path]::GetFullPath($Path)
                    $followed = $true
                    break
                }
            }
        }
        if (-not $followed) { return $prefix }
    }
    throw 'Too many filesystem links in Python path.'
}

function Resolve-BuildPython {
    param([Parameter(Mandatory)][string]$Repository)
    $root = [IO.Path]::TrimEndingDirectorySeparator((Resolve-BuildPythonPath -Path $Repository)) + [IO.Path]::DirectorySeparatorChar
    $override = [Environment]::GetEnvironmentVariable('HIMIND_HOST_PYTHON', 'Process')
    $candidates = [Collections.Generic.List[string]]::new()
    if ($override) {
        if (-not [IO.Path]::IsPathFullyQualified($override)) { throw 'HIMIND_HOST_PYTHON must be an absolute path to python.exe.' }
        $candidates.Add($override)
    }
    else {
        if ($env:UV_PYTHON_INSTALL_DIR) {
            foreach ($path in (Get-UvPythonCandidates -Directory $env:UV_PYTHON_INSTALL_DIR)) {
                $candidates.Add($path)
            }
        }
        if ($env:APPDATA) {
            foreach ($path in (Get-UvPythonCandidates -Directory ([IO.Path]::Combine($env:APPDATA, 'uv', 'python')))) {
                $candidates.Add($path)
            }
        }
        foreach ($directory in $env:PATH -split [IO.Path]::PathSeparator) {
            $directory = $directory.Trim('"')
            if ($directory -and [IO.Path]::IsPathFullyQualified($directory)) {
                $candidates.Add([IO.Path]::Combine($directory, 'python.exe'))
                $candidates.Add([IO.Path]::Combine($directory, 'python3.exe'))
            }
        }
    }
    foreach ($candidate in ($candidates | Select-Object -Unique)) {
        try {
            if ($candidate -match '[\\/]WindowsApps[\\/]') { continue }
            $item = Get-Item -LiteralPath (Resolve-BuildPythonPath -Path $candidate) -ErrorAction Stop
            if ($item -isnot [IO.FileInfo] -or $item.Length -eq 0 -or $item.Extension -ine '.exe' -or
                $item.FullName -match '[\\/]WindowsApps[\\/]' -or
                $item.FullName.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) { continue }
            $start = [Diagnostics.ProcessStartInfo]::new($item.FullName)
            $start.WorkingDirectory = [Environment]::SystemDirectory
            $start.UseShellExecute = $false
            $start.CreateNoWindow = $true
            $start.RedirectStandardInput = $true
            $start.RedirectStandardOutput = $true
            $start.RedirectStandardError = $true
            foreach ($argument in @('-I','-S','-B','-c','import json, os, sqlite3, struct, sys; sqlite3.connect(":memory:").execute("SELECT 1").fetchone(); print(json.dumps({"implementation":sys.implementation.name,"version":".".join(map(str,sys.version_info[:3])),"bits":8*struct.calcsize("P"),"executable":os.path.realpath(sys.executable),"base":os.path.realpath(sys.base_prefix),"sqlite":sqlite3.sqlite_version}))')) {
                $start.ArgumentList.Add($argument)
            }
            $process = [Diagnostics.Process]::Start($start)
            try {
                $process.StandardInput.Close()
                $stdout = $process.StandardOutput.ReadToEndAsync()
                $stderr = $process.StandardError.ReadToEndAsync()
                if (-not $process.WaitForExit(5000)) { $process.Kill($true); continue }
                if (-not [Threading.Tasks.Task]::WaitAll(@($stdout, $stderr), 1000) -or $process.ExitCode -ne 0) { continue }
                $probe = $stdout.Result | ConvertFrom-Json -AsHashtable
                $version = [version]$probe.version
                if ($probe.implementation -cne 'cpython' -or $version -lt [version]'3.12' -or $probe.bits -ne 64) { continue }
                $dll = Join-Path $probe.base "python$($version.Major)$($version.Minor).dll"
                $dllHash = Get-BuildFileHash $dll
                $exeHash = Get-BuildFileHash $probe.executable
                if ($dllHash -eq 'MISSING' -or $exeHash -eq 'MISSING' -or
                    $probe.executable -match '[\\/]WindowsApps[\\/]' -or
                    $probe.executable.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) { continue }
                return [ordered]@{ path=$probe.executable; implementation=$probe.implementation; version=$probe.version;
                    bits=$probe.bits; sqlite=$probe.sqlite; executable_sha256=$exeHash; runtime_sha256=$dllHash }
            }
            finally { $process.Dispose() }
        } catch {
            # Unusable/partial installs must not shadow a later PATH candidate.
            # A supplied override is the only candidate and never falls back.
            continue
        }
    }
    if ($override) { throw 'HIMIND_HOST_PYTHON does not identify a usable 64-bit CPython 3.12+ installation. Fix the absolute path; no fallback was used.' }
    throw 'A usable 64-bit CPython 3.12+ is required for Rust verification. Install managed Python (uv python install 3.12) or set HIMIND_HOST_PYTHON to a real python.exe. Windows Store aliases are ignored.'
}

function Enter-BuildPythonEnvironment {
    param([Parameter(Mandatory)][string]$Executable)
    $settings = @{
        HIMIND_HOST_PYTHON = $Executable
        PYTHONUTF8 = '1'
        PYTHONDONTWRITEBYTECODE = '1'
        PYTHONNOUSERSITE = '1'
    }
    $previous = @{}
    foreach ($entry in (Get-ChildItem Env:)) {
        if ($entry.Name -like 'PYTHON*') {
            $previous[$entry.Name] = $entry.Value
        }
    }
    foreach ($name in $settings.Keys) {
        if (-not $previous.ContainsKey($name)) {
            $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
        }
    }
    foreach ($name in $previous.Keys) {
        if ($settings.ContainsKey($name)) {
            [Environment]::SetEnvironmentVariable($name, $settings[$name], 'Process')
        } else {
            Remove-Item -LiteralPath "Env:$name"
        }
    }
    return $previous
}
