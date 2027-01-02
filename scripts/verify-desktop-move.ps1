<#
  The whole way from Electron to the Tauri shell on a clean Windows: install
  the bridge, let it find, download and start the new installer, and check
  that the data arrived. See implementation/desktop-move.md.

  <Trial> holds bridge-setup.exe, latest.yml and desktop\ (hichat-setup.exe,
  latest.yml). GitHub-hosted runner only; it uses the real profile folders.
#>
param([Parameter(Mandatory = $true)][string] $Trial)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-upgrade-runner-guard.ps1')
Assert-GitHubHostedWindowsRunner `
    -GitHubActions $env:GITHUB_ACTIONS `
    -RunnerEnvironment $env:RUNNER_ENVIRONMENT `
    -RunnerOS $env:RUNNER_OS `
    -RunnerTemp $env:RUNNER_TEMP `
    -IsWindowsHost $IsWindows

$Trial = [IO.Path]::GetFullPath($Trial)
$probe = Join-Path $PSScriptRoot '../e2e/scripts/move-from-installed-app.mjs'
$log = Join-Path $env:RUNNER_TEMP 'desktop-trial-server.txt'
$oldProfile = Join-Path $env:APPDATA 'HiChat!'
$newHome = Join-Path $env:LOCALAPPDATA 'net.hichat.app'
$moveState = Join-Path $newHome 'move.json'
$marker = [guid]::NewGuid().ToString('N')

foreach ($folder in @($oldProfile, "$oldProfile.moved", $newHome)) {
    if (Test-Path -LiteralPath $folder) { throw "Not a clean Windows: $folder exists." }
}

function Get-MoveState {
    if (-not (Test-Path -LiteralPath $moveState)) { return 'none' }
    try { return (Get-Content -LiteralPath $moveState -Raw | ConvertFrom-Json).state } catch { return 'unreadable' }
}

function Get-InstalledExe {
    $entry = Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall' | Get-ItemProperty |
        Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -like 'HiChat!*' }
    if (@($entry).Count -ne 1) { throw "Expected one installed HiChat, found $(@($entry).Count)." }
    return Join-Path (Split-Path ($entry.UninstallString -replace '^"([^"]+)".*$', '$1')) 'HiChat.exe'
}

# The programs are started for real; they must not reach the real server.
$hosts = Join-Path $env:SystemRoot 'System32\drivers\etc\hosts'
Add-Content -LiteralPath $hosts -Value "`r`n0.0.0.0 infinayazilim-discord.hf.space`r`n0.0.0.0 huggingface.co"
Clear-DnsClientCache

$server = Start-Process pwsh -ArgumentList @('-NoProfile', '-File', "`"$(Join-Path $PSScriptRoot 'serve-desktop-trial.ps1')`"", '-Root', "`"$Trial`"") `
    -RedirectStandardOutput $log -PassThru -WindowStyle Hidden
try {
    $setup = Start-Process -FilePath (Join-Path $Trial 'bridge-setup.exe') -ArgumentList '/S' -PassThru -WindowStyle Hidden
    if (-not $setup.WaitForExit(180000) -or $setup.ExitCode -ne 0) { throw 'The bridge was not installed.' }
    $exe = Get-InstalledExe
    $bridgeVersion = (Get-Item -LiteralPath $exe).VersionInfo.ProductVersion
    Write-Host "The bridge $bridgeVersion is installed."

    node $probe $exe $marker $log
    if ($LASTEXITCODE -ne 0) { throw 'The bridge did not start the move.' }

    $seen = ''
    $deadline = (Get-Date).AddSeconds(240)
    do {
        Start-Sleep -Milliseconds 500
        $state = Get-MoveState
        if ($state -ne $seen) { Write-Host "Move: $state"; $seen = $state }
        if ((Get-Date) -ge $deadline) { throw "The move stopped at '$state'." }
    } while ($state -ne 'done')

    $newVersion = (Get-Item -LiteralPath (Get-InstalledExe)).VersionInfo.ProductVersion
    if ([version]$newVersion -le [version]$bridgeVersion) { throw "Still version $newVersion." }
    if (Test-Path -LiteralPath (Join-Path (Split-Path $exe) 'resources\app.asar')) { throw 'Electron is still there.' }
    if (Test-Path -LiteralPath $oldProfile) { throw 'The old profile is still in its place.' }
    if (-not (Test-Path -LiteralPath "$oldProfile.moved")) { throw 'The old profile was not kept.' }
    if (Get-ChildItem -LiteralPath "$oldProfile.moved" -Filter 'desktop-move.bin*') { throw 'The export was left behind.' }
    Write-Host "Version $newVersion took over; the old profile is set aside."

    # A second start, as the person would do it.
    $running = { Get-Process -Name 'HiChat' -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe } }
    & $running | Stop-Process -Force
    Start-Sleep -Seconds 3
    Start-Process -FilePath $exe
    Start-Sleep -Seconds 15
    if (-not (& $running)) { throw 'The new program ended by itself.' }
    if ((Get-MoveState) -ne 'done') { throw 'The second start began the move again.' }
    & $running | Stop-Process -Force
    Start-Sleep -Seconds 3

    # The released program lets nobody look inside, so its files are read. The
    # import itself has compared every value with the export already.
    foreach ($store in @('Local Storage', 'IndexedDB')) {
        $files = Get-ChildItem -LiteralPath (Join-Path $newHome 'WebView2') -Recurse -File |
            Where-Object { $_.FullName -like "*\$store\*" }
        $holding = @($files | Where-Object {
            [Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes($_.FullName)).Replace("`0", '').Contains($marker)
        })
        if ($holding.Count -eq 0) { throw "The data did not arrive: $store ($(@($files).Count) files)." }
        Write-Host "The data of the Electron version is in the new $store."
    }
    Write-Host 'The move from Electron passed on a clean Windows.'
} catch {
    Write-Host '--- server'; Get-Content -LiteralPath $log -ErrorAction SilentlyContinue
    Write-Host '--- state'; Get-Content -LiteralPath $moveState -ErrorAction SilentlyContinue
    Get-ChildItem -LiteralPath (Join-Path $newHome 'logs') -File -ErrorAction SilentlyContinue |
        ForEach-Object { Write-Host "--- $($_.Name)"; Get-Content -LiteralPath $_.FullName -Tail 60 }
    throw
} finally {
    Get-Process -Name 'HiChat' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
}
