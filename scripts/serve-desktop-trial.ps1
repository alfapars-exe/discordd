<#
  A release address on this computer, for trials of the move from Electron.
  <Root>\latest.yml is the bridge's own version, <Root>\desktop\ the new one.
  Answers 127.0.0.1 only. Runs in Windows PowerShell 5.1 and later.
#>
param(
    [Parameter(Mandatory = $true)][string] $Root,
    [int] $Port = 8791
)

$ErrorActionPreference = 'Stop'
$files = @('latest.yml', 'desktop/latest.yml', 'desktop/hichat-setup.exe')
$listener = New-Object System.Net.HttpListener
$listener.Prefixes.Add("http://127.0.0.1:$Port/")
$listener.Start()
Write-Host "Serving $Root on port $Port."
while ($true) {
    $context = $listener.GetContext()
    $name = $context.Request.Url.AbsolutePath.TrimStart('/')
    $response = $context.Response
    try {
        if ($files -cnotcontains $name) {
            $response.StatusCode = 404
        } else {
            $stream = [IO.File]::OpenRead((Join-Path $Root $name))
            try {
                $response.ContentLength64 = $stream.Length
                if ($context.Request.HttpMethod -ne 'HEAD') { $stream.CopyTo($response.OutputStream) }
            } finally { $stream.Dispose() }
        }
        Write-Host "$($response.StatusCode) $name"
    } catch {
        # The updater may hang up; the next request must still be answered.
        Write-Host "failed $name $($_.Exception.Message)"
    } finally {
        try { $response.Close() } catch { Write-Host "closed early $name" }
    }
}
