// "Silence the speakers while connected": mute the Mac's own output. The capture takes the sound
// before the output's volume, so the device still hears everything.
import CoreAudio
import Foundation

private func property(_ s: AudioObjectPropertySelector, _ scope: AudioObjectPropertyScope) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress(mSelector: s, mScope: scope, mElement: kAudioObjectPropertyElementMain)
}

/// Mute the current output. Returns its device ID, or 0 if it was muted already or can't be.
@_cdecl("aether_mac_speakers_mute")
public func aether_mac_speakers_mute() -> UInt32 {
    var id = AudioDeviceID(0), size = UInt32(MemoryLayout<AudioDeviceID>.size)
    var a = property(kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyScopeGlobal)
    guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &a, 0, nil, &size, &id) == noErr, id != 0 else { return 0 }
    var m = property(kAudioDevicePropertyMute, kAudioDevicePropertyScopeOutput)
    var on = UInt32(0); size = UInt32(MemoryLayout<UInt32>.size)
    guard AudioObjectHasProperty(id, &m), AudioObjectGetPropertyData(id, &m, 0, nil, &size, &on) == noErr, on == 0 else { return 0 }
    return setMuted(id, true) ? id : 0
}

@_cdecl("aether_mac_speakers_unmute")
public func aether_mac_speakers_unmute(_ id: UInt32) -> Bool { setMuted(id, false) }

private func setMuted(_ id: AudioDeviceID, _ on: Bool) -> Bool {
    var m = property(kAudioDevicePropertyMute, kAudioDevicePropertyScopeOutput)
    var v = UInt32(on ? 1 : 0)
    return AudioObjectSetPropertyData(id, &m, 0, nil, UInt32(MemoryLayout<UInt32>.size), &v) == noErr
}
