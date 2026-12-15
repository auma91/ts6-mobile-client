# Standalone foreground Windows PowerShell 5.1 owner. See README for invocation.
# The only child is the fixed offline validator. No child mode can do DNS.
$ErrorActionPreference = 'Stop'
$PSModuleAutoLoadingPreference = 'None'
$ProgressPreference = $WarningPreference = $InformationPreference = 'SilentlyContinue'

function Confirm-OfflineAddress([string]$Text, [switch]$Answers) {
    $child = [Diagnostics.Process]::new()
    $started = $false
    try {
        $info = $child.StartInfo
        $info.FileName = $connect
        $info.UseShellExecute = $false
        $info.RedirectStandardInput = $true
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        if ($Answers -and $prepareOpening) {
            $info.Arguments = '--prepare-opening'
            $code = 8
            $expected = 'Direct route resolved. Authorized host build required. No server traffic or login.' + [char]10
        } elseif ($Answers) {
            $info.Arguments = '--preview-answers'
            $code = 0
            $expected = ''
        } else {
            $info.Arguments = '--check-address'
            $code = 6
            $expected = 'Valid server name. Platform DNS required. No DNS or sockets used. No trust established. No login. Connection gated pending approval.' + [char]10
        }
        $started = $child.Start()
        if (!$started) { throw }
        $bytes = [Text.Encoding]::ASCII.GetBytes($Text)
        $child.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
        $child.StandardInput.Close()
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne $code) { throw }

        # Check every byte and EOF. Never forward diagnostics or accept a prefix.
        $out = $child.StandardOutput.BaseStream
        foreach ($byte in [Text.Encoding]::ASCII.GetBytes($expected)) {
            if ($out.ReadByte() -ne $byte) { throw }
        }
        if ($out.ReadByte() -ne -1 -or $child.StandardError.BaseStream.ReadByte() -ne -1) { throw }
    } finally {
        if ($started -and !$child.HasExited) {
            $child.Kill()
            $child.WaitForExit()
        }
        $child.Dispose()
    }
}

function Invoke-DirectPreview {
    [CmdletBinding()]
    param()

    # 260 bytes plus optional CRLF and one overflow byte. ASCII replacement
    # characters cannot match the grammar. Require EOF before starting work.
    $stream = [Console]::OpenStandardInput()
    $bytes = [byte[]]::new(263)
    $length = 0
    do {
        $read = $stream.Read($bytes, $length, $bytes.Length - $length)
        $length += $read
        if ($length -eq $bytes.Length) { throw }
    } while ($read)
    $text = [Text.Encoding]::ASCII.GetString($bytes, 0, $length)
    $label = '[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?'
    if ($text -cnotmatch ('\A(' + $label + '(?:\.' + $label + ')+)\.?:([0-9]{1,5})(?:\r?\n)?\z')) { throw }
    $fqdn = $Matches[1] + '.'
    $port = $Matches[2]
    Confirm-OfflineAddress -Text $text

    if ($PSCmdlet.Stopping) { throw }
    $module = $PSHOME + '\Modules\DnsClient\DnsClient.psd1'
    $null = Microsoft.PowerShell.Core\Import-Module -Name $module -ErrorAction Stop
    $count = 0
    $batch = $port + [char]10
    if ($PSCmdlet.Stopping) { throw }
    DnsClient\Resolve-DnsName -Name $fqdn -Type A_AAAA -DnsOnly -NoHostsFile -QuickTimeout -ErrorAction Stop |
        ForEach-Object {
            $count++
            $owner = [string]$_.Name
            if (!$owner.EndsWith('.')) { $owner += '.' }
            $type = [int]$_.Type
            $ip = [string]$_.IPAddress
            if ($count -gt 16 -or [int]$_.Section -ne 1 -or
                ![string]::Equals($owner, $fqdn, [StringComparison]::OrdinalIgnoreCase) -or
                ($type -ne 1 -and $type -ne 28) -or $ip -cnotmatch '\A[0-9A-Fa-f:.]{1,45}\z') { throw }
            $batch += [string]$type + ' ' + $ip + [char]10
        }
    if (!$count -or $PSCmdlet.Stopping) { throw }
    Confirm-OfflineAddress -Answers -Text ($batch + '.' + [char]10)
}

try {
    $prepareOpening = $args.Count -eq 1 -and $args[0] -ceq '-PrepareOpening'
    if (($args.Count -and !$prepareOpening) -or $ExecutionContext.SessionState.LanguageMode -ne 'FullLanguage' -or
        $PSVersionTable.PSVersion.Major -ne 5 -or $PSVersionTable.PSVersion.Minor -ne 1 -or
        ![Console]::IsInputRedirected -or ![Environment]::Is64BitProcess) { exit 1 }
    $argv = [Environment]::GetCommandLineArgs()
    if ($argv.Length -ne (6 + [int]$prepareOpening) -or
        ($prepareOpening -and $argv[6] -cne '-PrepareOpening') -or
        $argv[1] -ne '-NoLogo' -or $argv[2] -ne '-NoProfile' -or
        $argv[3] -ne '-NonInteractive' -or $argv[4] -ne '-File' -or $argv[5] -ne $PSCommandPath -or
        $PSHOME -ne ([Environment]::SystemDirectory + '\WindowsPowerShell\v1.0') -or
        [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName -ne ($PSHOME + '\powershell.exe')) { exit 1 }

    if ($PSScriptRoot -cnotmatch '\A[A-Za-z]:\\' -or
        [IO.DriveInfo]::new($PSScriptRoot).DriveType -ne 'Fixed') { exit 1 }
    $connect = $PSScriptRoot
    foreach ($part in 'target', 'release', 'examples', 'connect.exe') {
        $connect += '\' + $part
        if ([IO.File]::GetAttributes($connect) -band [IO.FileAttributes]::ReparsePoint) { exit 1 }
    }
    Invoke-DirectPreview
    if ($prepareOpening) { exit 8 }
    exit 0
} catch { exit 1 }
