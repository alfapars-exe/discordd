# Ends only this trial: its own executable and the WebView2 processes of its profile.
param([Parameter(Mandatory)][string]$TrialProfile)
Get-CimInstance Win32_Process -Filter "Name='hichat-tauri-viability.exe' OR Name='msedgewebview2.exe'" |
  Where-Object { $_.Name -eq 'hichat-tauri-viability.exe' -or $_.CommandLine.Contains($TrialProfile) } |
  ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
