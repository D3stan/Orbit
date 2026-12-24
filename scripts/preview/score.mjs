// Original 120 BPM instrumental. Additive synthesis at 48 kHz, stereo float PCM.
export function score(seconds) {
  const rate = 48000, mix = new Float32Array(rate * seconds * 2);
  const tau = 2 * Math.PI;
  function sound(start, length, level, pan, sample) {
    const offset = Math.round(start * rate);
    for (let i = 0; i < length * rate && offset + i < seconds * rate; ++i) {
      const t = i / rate;
      const value = level * sample(t) * Math.min(1, t * 500, (length - t) * 20);
      mix[2 * (i + offset)] += value * (1 - pan);
      mix[2 * (i + offset) + 1] += value * (1 + pan);
    }
  }
  function key(time, note, length, level, pan = 0) {
    const w = tau * 440 * 2 ** ((note - 69) / 12);
    sound(time, length, level, pan, t => {
      const phase = w * t;
      const tone = Math.sin(phase + 0.54 * Math.sin(phase * 2) * Math.exp(-t * 9));
      return Math.min(t * 80, 1) * Math.exp(-3.2 * t / length) *
        (tone + 0.22 * Math.sin(phase * 2.005) + 0.14 * Math.sin(phase * 0.998));
    });
  }
  const chords = [[38, 57, 61, 64, 66], [42, 57, 61, 64, 68], [35, 54, 57, 61, 64], [40, 56, 59, 62, 66], [33, 52, 59, 61, 64]];
  let seed = 512;
  const noise = () => ((seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0) / 2147483648 - 1);
  for (let bar = 0; bar < 10; ++bar) {
    const [bass, ...keys] = chords[bar % 5];
    const start = bar * 2;
    keys.forEach((note, i) => key(start + i * 0.009, note, 2.55, 0.073, (i - 1.5) * 0.27));
    key(start, bass, 1.85, 0.125);
    if (bar === 9) break;
    key(start + 1.25, bass + 12, 0.62, 0.079);
    for (const beat of [0, 1, 1.75]) {
      sound(start + beat, 0.31, beat === 1.75 ? 0.057 : 0.12, 0,
        t => Math.sin(tau * (50 * t + 2.4 * (1 - Math.exp(-t * 46)))) * Math.exp(-16 * t));
    }
    for (let i = 1; i < 8; ++i) {
      const snare = i % 4 === 2;
      sound(start + i / 4, 0.13, snare ? 0.036 : 0.016, 0.14 * (i % 2 ? 1 : -1),
        t => noise() * Math.exp(-(snare ? 34 : 66) * t));
    }
    key(start + 0.75, keys[bar % 4] + 12, 0.89, 0.049, 0.28);
    key(start + 1.5, keys[(bar + 2) % 4] + 12, 0.82, 0.053, -0.25);
  }
  for (const hit of [2.5, 6.5, 6.75, 6.875, 7, 7.125, 11.5]) {
    sound(hit, 0.08, 0.047, 0, t => Math.exp(-58 * t) * (Math.sin(tau * t * 880) + noise()));
  }
  for (const hit of [3, 6, 10, 13, 17]) {
    let low = 0;
    sound(hit - 0.32, 0.62, 0.095, 0.1, t => {
      low += 0.13 * (noise() - low);
      return low * Math.sin(Math.PI * t / 0.62) ** 3;
    });
  }
  for (const time of [7.5, 14]) {
    key(time, 76, 0.86, 0.066, -0.25); key(time + 0.25, 81, 1.3, 0.052, 0.25);
  }
  for (let i = 0; i < mix.length; ++i) {
    const delayed = i - rate * 0.75;
    if (delayed >= 0) mix[i] += mix[delayed ^ 1] * 0.18;
    mix[i] = 0.84 * Math.tanh(mix[i] * 1.65) * Math.min(1, (mix.length - i) / rate);
  }
  return Buffer.from(mix.buffer);
}
