export type NotificationTone = "success" | "error" | "attention" | "update";

let audioContext: AudioContext | null = null;

function context(): AudioContext | null {
  if (audioContext) return audioContext;
  const candidate = window as unknown as {
    AudioContext?: typeof AudioContext;
    webkitAudioContext?: typeof AudioContext;
  };
  const AudioContextClass = candidate.AudioContext ?? candidate.webkitAudioContext;
  if (!AudioContextClass) return null;
  try {
    audioContext = new AudioContextClass();
    return audioContext;
  } catch {
    return null;
  }
}

/** Plays a short, quiet synthesized cue. No external audio file is loaded. */
export function playNotificationSound(tone: NotificationTone) {
  const audio = context();
  if (!audio) return;
  if (audio.state === "suspended") void audio.resume().catch(() => undefined);
  const patterns: Record<NotificationTone, number[]> = {
    success: [523.25, 659.25, 783.99],
    error: [329.63, 246.94],
    attention: [440, 554.37],
    update: [493.88, 659.25],
  };
  const notes = patterns[tone];
  const start = audio.currentTime + 0.015;
  notes.forEach((frequency, index) => {
    const oscillator = audio.createOscillator();
    const gain = audio.createGain();
    const at = start + index * 0.105;
    oscillator.type = tone === "error" ? "triangle" : "sine";
    oscillator.frequency.setValueAtTime(frequency, at);
    gain.gain.setValueAtTime(0.0001, at);
    gain.gain.exponentialRampToValueAtTime(0.045, at + 0.018);
    gain.gain.exponentialRampToValueAtTime(0.0001, at + 0.16);
    oscillator.connect(gain);
    gain.connect(audio.destination);
    oscillator.start(at);
    oscillator.stop(at + 0.18);
  });
}
