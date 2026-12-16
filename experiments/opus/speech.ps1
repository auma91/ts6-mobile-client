# Local speech only. The synthesizer writes signed mono PCM to memory.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Speech
$format = [System.Speech.AudioFormat.SpeechAudioFormatInfo]::new(48000, 16, 1)
$writer = [System.IO.BinaryWriter]::new([Console]::OpenStandardOutput())
try {
    foreach ($phrase in @('Amber lantern. Seven small boats cross the river.', 'Blue train arriving at platform two. Stand clear.')) {
        $stream = [System.IO.MemoryStream]::new()
        $voice = [System.Speech.Synthesis.SpeechSynthesizer]::new()
        try {
            $voice.SetOutputToAudioStream($stream, $format)
            $voice.Speak($phrase)
            if ($stream.Length -lt 48000 -or $stream.Length -gt 960000) { throw 'unexpected speech duration' }
            $writer.Write([int]$stream.Length)
            $stream.WriteTo($writer.BaseStream)
        } finally {
            $voice.Dispose()
            $stream.Dispose()
        }
    }
} finally {
    $writer.Dispose()
}
