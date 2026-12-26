# Full 18-command A/B probe against a given pipe.
param(
    [string]$Pipe = "WeaselNamedPipeRS",
    [string]$User = $env:USERNAME,
    [string]$Out = "full_dump.txt"
)

$ErrorActionPreference = "Stop"
$target = "$User\$Pipe"
$client = New-Object System.IO.Pipes.NamedPipeClientStream(".", $target, [System.IO.Pipes.PipeDirection]::InOut, [System.IO.Pipes.PipeOptions]::None)
$client.Connect(3000)

function Invoke-Transact {
    param($c, [uint32]$msg, [uint32]$wp, [uint32]$lp)
    $req = New-Object byte[] 12
    [BitConverter]::GetBytes($msg).CopyTo($req, 0)
    [BitConverter]::GetBytes($wp).CopyTo($req, 4)
    [BitConverter]::GetBytes($lp).CopyTo($req, 8)
    $c.Write($req, 0, 12)
    $c.Flush()
    $resp = New-Object byte[] 65536
    $n = $c.Read($resp, 0, $resp.Length)
    $result = [BitConverter]::ToUInt32($resp, 0)
    $body = ""
    if ($n -gt 4) { $body = [System.Text.Encoding]::Unicode.GetString($resp, 4, $n - 4) }
    return @{ result = $result; body = $body; len = $n }
}

$lines = New-Object System.Collections.Generic.List[string]
function Log([string]$s) { $lines.Add($s) }

# Start session
$r = Invoke-Transact $client 0x8002 0 0
$sid = $r.result
Log ("START_SESSION sid={0}" -f $sid)

# Type khlg to have candidates
foreach ($kc in @(0x6B,0x68,0x6C,0x67)) {
    $r = Invoke-Transact $client 0x8004 ([uint32]$kc) $sid
    Log ("KEY 0x{0:X2} result={1} bodylen={2}" -f $kc, $r.result, $r.len)
}

# Highlight candidate index 1
$r = Invoke-Transact $client 0x800F 1 $sid
Log ("HIGHLIGHT_CAND result={0} bodylen={1}" -f $r.result, $r.len)

# Change page forward
$r = Invoke-Transact $client 0x8010 0 $sid
Log ("CHANGE_PAGE result={0} bodylen={1}" -f $r.result, $r.len)

# Focus in/out
$r = Invoke-Transact $client 0x8006 0 $sid
Log ("FOCUS_IN result={0} bodylen={1}" -f $r.result, $r.len)
$r = Invoke-Transact $client 0x8007 0 $sid
Log ("FOCUS_OUT result={0} bodylen={1}" -f $r.result, $r.len)

# Commit composition
$r = Invoke-Transact $client 0x800B 0 $sid
Log ("COMMIT_COMPOSITION result={0} bodylen={1}" -f $r.result, $r.len)

# New session for clear/select tests
$r = Invoke-Transact $client 0x8002 0 0
$sid2 = $r.result
foreach ($kc in @(0x6B,0x68)) {
    $r = Invoke-Transact $client 0x8004 ([uint32]$kc) $sid2
}
$r = Invoke-Transact $client 0x800E 0 $sid2
Log ("SELECT_CAND result={0} bodylen={1}" -f $r.result, $r.len)
$r = Invoke-Transact $client 0x800C 0 $sid2
Log ("CLEAR_COMPOSITION result={0} bodylen={1}" -f $r.result, $r.len)

# Echo / maintenance
$r = Invoke-Transact $client 0x8001 0 $sid
Log ("ECHO result={0}" -f $r.result)
$r = Invoke-Transact $client 0x8009 0 0
Log ("START_MAINT result={0}" -f $r.result)
$r = Invoke-Transact $client 0x800A 0 0
Log ("END_MAINT result={0}" -f $r.result)

Invoke-Transact $client 0x8003 0 $sid | Out-Null
Invoke-Transact $client 0x8003 0 $sid2 | Out-Null
$client.Close()
[System.IO.File]::WriteAllLines($Out, $lines, [System.Text.Encoding]::UTF8)
Write-Host ("dumped {0} lines to {1}" -f $lines.Count, $Out)
