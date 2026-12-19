// Keep slow offline rendering off the main thread, which also services the
// live audio callback. The worker owns a separate synth for this take.
import { SoundHallWasm } from "./sound-hall.js";

self.onmessage = async ({ data }) => {
  const { wasm, sampleRate, room, gain, reverb, chorus, midi, score } = data;
  let synth;
  try {
    synth = await SoundHallWasm.instantiate(wasm, sampleRate, 64);
    synth.setRoom(...room);
    synth.setMasterGain(gain);
    synth.setReverbMix(reverb);
    synth.setChorusMix(chorus);
    const duration = midi ? synth.loadSmf(midi) : synth.loadScore(score);
    if (duration < 0) throw new Error(synth.lastError() || "Cannot read score");
    const wav = synth.exportSongWav(true);
    if (!wav) throw new Error(synth.lastError() || "Cannot render WAV");
    self.postMessage({ wav }, [wav.buffer]);
  } catch (err) {
    self.postMessage({ error: err.message || String(err) });
  } finally {
    synth?.dispose();
  }
};
