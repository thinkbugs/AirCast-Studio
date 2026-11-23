param(
    [string]$Ip = '192.168.0.37',
    [int]$Port = 52266,
    [int]$Minutes = 6
)
$ErrorActionPreference = 'Stop'
$crlf = [char]13 + [char]10
$request = 'OPTIONS * RTSP/1.0' + $crlf + 'CSeq: 1' + $crlf + 'User-Agent: AirPlay/347.1' + $crlf + $crlf
$bytes = [Text.Encoding]::ASCII.GetBytes($request)
$deadline = (Get-Date).AddMinutes($Minutes)
$try = 0
while ((Get-Date) -lt $deadline) {
    $try++
    $client = New-Object System.Net.Sockets.TcpClient
    try {
        $client.Connect($Ip, $Port)
        $stream = $client.GetStream()
        $stream.ReadTimeout = 3000
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush()
        $buffer = New-Object byte[] 8192
        $n = $stream.Read($buffer, 0, 8192)
        Write-Output ("try {0}: ANSWERED ({1} bytes)" -f $try, $n)
        Write-Output ([Text.Encoding]::ASCII.GetString($buffer, 0, $n))
        $client.Close()
        exit 0
    } catch {
        Write-Output ("try {0}: silent - {1}" -f $try, $_.Exception.Message.Split("`n")[0])
        $client.Close()
    }
    Start-Sleep -Seconds 20
}
Write-Output 'still silent when the window closed'
exit 1
