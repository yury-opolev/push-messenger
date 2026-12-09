# A minimal TURN client over TCP (RFC 8656 Allocate and Refresh, long-term credentials)
# for deploy/helm/test-chart-cluster.ps1: it holds an allocation open across a secret
# rotation, which turnutils_uclient cannot. Dot-source it; nothing here prints a secret.
#
#   $session = New-TurnSession '127.0.0.1' 3478 $username $password
#   (Invoke-TurnAllocate $session).ok; (Invoke-TurnRefresh $session).ok; Close-TurnSession $session

$script:TurnCookie = [byte[]](0x21, 0x12, 0xA4, 0x42)

function New-TurnSession([string] $hostName, [int] $port, [string] $username, [string] $password) {
    $client = [Net.Sockets.TcpClient]::new()
    $client.Connect($hostName, $port)
    $client.ReceiveTimeout = 10000
    @{ client = $client; stream = $client.GetStream(); username = $username; password = $password
        realm = $null; nonce = $null }
}

function Close-TurnSession($session) {
    if ($session -and $session.client) { $session.client.Dispose() }
}

function TurnBigEndian([int] $value, [int] $bytes) {
    $out = [byte[]]::new($bytes)
    for ($i = $bytes - 1; $i -ge 0; $i--) { $out[$i] = $value -band 0xFF; $value = $value -shr 8 }
    , $out
}

function TurnAttribute([int] $type, [byte[]] $value) {
    $padding = (4 - ($value.Length % 4)) % 4
    , ([byte[]]((TurnBigEndian $type 2) + (TurnBigEndian $value.Length 2) + $value + [byte[]]::new($padding)))
}

# A request of $method (3 Allocate, 4 Refresh) with $attributes, signed when the session
# knows the realm and nonce: MESSAGE-INTEGRITY is HMAC-SHA1 keyed with
# MD5(username:realm:password) over the message whose length already counts it.
function TurnRequest($session, [int] $method, [byte[]] $attributes) {
    $transaction = [byte[]]::new(12)
    [Security.Cryptography.RandomNumberGenerator]::Fill($transaction)
    $body = $attributes
    if ($session.realm) {
        $utf8 = [Text.Encoding]::UTF8
        $body += TurnAttribute 0x0006 $utf8.GetBytes($session.username)
        $body += TurnAttribute 0x0014 $session.realm
        $body += TurnAttribute 0x0015 $session.nonce
        $realmText = $utf8.GetString($session.realm)
        $key = [Security.Cryptography.MD5]::HashData($utf8.GetBytes("$($session.username):${realmText}:$($session.password)"))
        $header = [byte[]]((TurnBigEndian $method 2) + (TurnBigEndian ($body.Length + 24) 2) + $script:TurnCookie + $transaction)
        $mac = [Security.Cryptography.HMACSHA1]::HashData($key, [byte[]]($header + $body))
        $body += TurnAttribute 0x0008 $mac
    }
    , ([byte[]]((TurnBigEndian $method 2) + (TurnBigEndian $body.Length 2) + $script:TurnCookie + $transaction + $body))
}

function TurnRead($stream, [int] $count) {
    $buffer = [byte[]]::new($count)
    $read = 0
    while ($read -lt $count) {
        $n = $stream.Read($buffer, $read, $count - $read)
        if ($n -le 0) { throw 'the TURN server closed the connection' }
        $read += $n
    }
    , $buffer
}

# Sends $message and returns the response: class (success, error), error code, attributes.
function TurnExchange($session, [byte[]] $message) {
    $session.stream.Write($message, 0, $message.Length)
    $header = TurnRead $session.stream 20
    $length = ([int]$header[2] -shl 8) -bor $header[3]
    $body = if ($length) { TurnRead $session.stream $length } else { [byte[]]@() }
    $type = ([int]$header[0] -shl 8) -bor $header[1]
    $attributes = @{}
    $offset = 0
    while ($offset + 4 -le $body.Length) {
        $attributeType = ([int]$body[$offset] -shl 8) -bor $body[$offset + 1]
        $attributeLength = ([int]$body[$offset + 2] -shl 8) -bor $body[$offset + 3]
        $value = [byte[]]::new($attributeLength)
        [Array]::Copy($body, $offset + 4, $value, 0, $attributeLength)
        $attributes[$attributeType] = $value
        $offset += 4 + $attributeLength + ((4 - ($attributeLength % 4)) % 4)
    }
    $code = 0
    if ($attributes.ContainsKey(0x0009)) {
        $value = $attributes[0x0009]
        $code = ($value[2] -band 0x07) * 100 + $value[3]
    }
    @{ success = ($type -band 0x0110) -eq 0x0100; error = ($type -band 0x0110) -eq 0x0110; code = $code
        attributes = $attributes }
}

# Sends a request, answering a 401 (first contact) or 438 (stale nonce) challenge once.
function TurnTransact($session, [int] $method, [byte[]] $attributes) {
    $response = TurnExchange $session (TurnRequest $session $method $attributes)
    if ($response.error -and $response.code -in 401, 438 -and $response.attributes.ContainsKey(0x0015)) {
        if ($response.attributes.ContainsKey(0x0014)) { $session.realm = $response.attributes[0x0014] }
        $session.nonce = $response.attributes[0x0015]
        $response = TurnExchange $session (TurnRequest $session $method $attributes)
    }
    @{ ok = [bool]$response.success; code = $response.code }
}

# Allocate a UDP relay (REQUESTED-TRANSPORT 17).
function Invoke-TurnAllocate($session) {
    TurnTransact $session 3 (TurnAttribute 0x0019 ([byte[]](17, 0, 0, 0)))
}

# Refresh the allocation for $lifetime seconds (0 releases it).
function Invoke-TurnRefresh($session, [int] $lifetime = 600) {
    TurnTransact $session 4 (TurnAttribute 0x000D (TurnBigEndian $lifetime 4))
}

# TURN REST credentials minted from $secret: "<expiry>:<user>" and base64(HMAC-SHA1).
function New-TurnRestCredential([string] $secret, [string] $user = 'chart-cluster') {
    $username = "$([DateTimeOffset]::UtcNow.AddMinutes(10).ToUnixTimeSeconds()):$user"
    $hmac = [Security.Cryptography.HMACSHA1]::new([Text.Encoding]::UTF8.GetBytes($secret))
    @{ username = $username
        password = [Convert]::ToBase64String($hmac.ComputeHash([Text.Encoding]::UTF8.GetBytes($username))) }
}
