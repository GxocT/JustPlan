// Short built-in attention chime, synthesized with Web Audio: no audio file
// or external asset. Playback never throws; a missing chime must not affect
// the UI.

let audioContext: AudioContext | null = null;
let unlockBound = false;

function getContext(): AudioContext | null {
  if (typeof AudioContext === "undefined") return null;
  if (audioContext === null) {
    audioContext = new AudioContext();
  }
  return audioContext;
}

function tone(
  context: AudioContext,
  start: number,
  frequency: number,
  duration: number,
  peak: number,
): void {
  const oscillator = context.createOscillator();
  const gain = context.createGain();
  oscillator.type = "sine";
  oscillator.frequency.setValueAtTime(frequency, start);
  gain.gain.setValueAtTime(0, start);
  gain.gain.linearRampToValueAtTime(peak, start + 0.012);
  gain.gain.exponentialRampToValueAtTime(0.0001, start + duration);
  oscillator.connect(gain);
  gain.connect(context.destination);
  oscillator.start(start);
  oscillator.stop(start + duration + 0.02);
  oscillator.onended = () => {
    try {
      oscillator.disconnect();
      gain.disconnect();
    } catch {
      // Nodes already torn down: nothing to release.
    }
  };
}

function bindUnlock(context: AudioContext): void {
  if (unlockBound) return;
  unlockBound = true;
  const unlock = () => {
    window.removeEventListener("pointerdown", unlock, true);
    window.removeEventListener("keydown", unlock, true);
    void context.resume().catch(() => {});
  };
  window.addEventListener("pointerdown", unlock, true);
  window.addEventListener("keydown", unlock, true);
}

export function playAttentionChime(): void {
  try {
    const context = getContext();
    if (!context) return;
    if (context.state === "suspended") {
      bindUnlock(context);
      // Resume opportunistically: if a gesture already unlocked audio this
      // succeeds, otherwise the pending unlock listeners resume it later.
      void context.resume().catch(() => {});
    }
    const now = context.currentTime;
    // Two-tone "pi-bim": a higher second blip right after the first.
    tone(context, now, 880, 0.09, 0.075);
    tone(context, now + 0.1, 1174.66, 0.12, 0.065);
  } catch {
    // Autoplay policy or an unavailable audio device: stay silent.
  }
}
