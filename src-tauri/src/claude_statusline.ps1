$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)
[Console]::InputEncoding = $OutputEncoding
[Console]::OutputEncoding = $OutputEncoding
$inputJson = [Console]::In.ReadToEnd()
$bridgeDir = Split-Path -Parent $MyInvocation.MyCommand.Path
try {
    $payload = $inputJson | ConvertFrom-Json
    $limits = $payload.rate_limits
    # Save connection health even before the first subscription usage response.
    $health = @{ received_at = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds(); missing_limits = ($null -eq $limits.five_hour -and $null -eq $limits.seven_day) }
    $healthTemp = Join-Path $bridgeDir ('connection-' + [Guid]::NewGuid().ToString('N') + '.tmp')
    [IO.File]::WriteAllText($healthTemp, ($health | ConvertTo-Json -Compress), [Text.UTF8Encoding]::new($false))
    Move-Item -LiteralPath $healthTemp -Destination (Join-Path $bridgeDir 'connection.json') -Force
    if ($null -ne $limits.five_hour -or $null -ne $limits.seven_day) {
        $snapshot = @{ checked_at = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() }
        foreach ($key in @('five_hour', 'seven_day')) {
            $window = $limits.$key
            if ($null -ne $window.used_percentage) {
                $snapshot[$key] = @{ utilization = $window.used_percentage; resets_at = $window.resets_at }
            }
        }
        $cache = Join-Path $bridgeDir 'usage.json'
        $temp = Join-Path $bridgeDir ('usage-' + [Guid]::NewGuid().ToString('N') + '.tmp')
        [IO.File]::WriteAllText($temp, ($snapshot | ConvertTo-Json -Compress -Depth 5), [Text.UTF8Encoding]::new($false))
        Move-Item -LiteralPath $temp -Destination $cache -Force
    }
} catch {
    # A missing window must not interrupt Claude Code or replace the last snapshot.
}

# Preserve the user's previous status line, with the same JSON input.
$previousFile = Join-Path $bridgeDir 'previous-statusline.json'
if (Test-Path -LiteralPath $previousFile) {
    try {
        $previous = Get-Content -LiteralPath $previousFile -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($previous.type -eq 'command' -and $previous.command) {
            $inputJson | & $env:ComSpec /d /s /c $previous.command
            exit 0
        }
    } catch {}
}
Write-Output 'Earlybolt usage connected'
