// Run with node --test tools/tests/*.test.mjs. Set SOUND_HALL_WASM to test a fresh build.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { SoundHallWasm } from "../../web/sound-hall.js";

globalThis.window = { addEventListener() {} };
const { DEMO_SCORES, SoundHallStudioApp } = await import("../../web/app.js");
const wasm = await readFile(process.env.SOUND_HALL_WASM ?? new URL("../../web/sound_hall_wasm.wasm", import.meta.url));

async function synthFor(t) {
  const synth = await SoundHallWasm.instantiate(wasm, 22050, 32);
  t.after(() => synth.dispose());
  return synth;
}

test("patch inspection is non-destructive and edits are atomic", async (t) => {
  const synth = await synthFor(t);
  const info = synth.patchInfo(0, 5, { "op2.ratio": 3.125 });
  assert.equal(info.parameters["op2.ratio"].value, 3.125);
  assert.ok(info.parameters.algorithm.choices.includes("parallel"));
  assert.equal(synth.channelProgram(0), 0);
  const pulse = synth.patchInfo(0, 81, { osc1_width: 0.25, osc1_wave: 4 });
  assert.equal(pulse.parameters.osc1_width.value, 0.25);

  synth.setPatch(0, 0, 5, { "op2.ratio": 3.125, gain: 0 });
  assert.throws(() => synth.setPatch(0, 3, 127), /unknown preset/);
  assert.throws(() => synth.setPatch(9, 0, 5), RangeError);
  assert.throws(() => synth.setPatch(256, 0, 5), RangeError);
  assert.throws(() => synth.setPatch(0, 0, 81, { gain: 1, cutoff_hz: -1 }), /cutoff_hz/);
  assert.throws(() => synth.setPatch(0, 0, 5, { "gain=1 attack": 2 }), TypeError);
  assert.throws(() => synth.setPatch(0, 0, 5, { "op1.ratio": NaN }), TypeError);
  assert.equal(synth.channelProgram(0), 5);
  const left = new Float32Array(1024);
  const right = new Float32Array(1024);
  synth.noteOn(0, 60);
  synth.renderPlanar(left, right);
  assert.ok(left.every((v) => v === 0));
  synth.programChange(0, 5);
  synth.noteOn(0, 64);
  synth.renderPlanar(left, right);
  assert.ok(left.some((v) => Math.abs(v) > 0.001));
});

test("the web session demo plays, and drops and failed edits keep the export state honest", async (t) => {
  const synth = await synthFor(t);
  const app = Object.assign(Object.create(SoundHallStudioApp.prototype), {
    synth,
    elScoreTextarea: { value: "" },
    elScoreStatus: {},
    elBtnSeqPlay: {},
    async ensureAudioStarted() {},
    updateTimelineReadout() {},
  });
  await app.importFile({ name: "ripple.shp", text: async () => DEMO_SCORES[7] });
  assert.ok(synth.seqIsPlaying(), synth.lastError());
  assert.equal(synth.channelProgram(0), 12);
  assert.equal(synth.channelProgram(1), 5);
  const left = new Float32Array(2048);
  synth.renderPlanar(left, new Float32Array(2048));
  assert.ok(left.every(Number.isFinite) && left.some((v) => Math.abs(v) > 0.001));

  app.elScoreTextarea.value = "session 1\ntrack lead 0 0:5\npatch typo=2";
  app.scoreDirty = true;
  assert.equal(app.ensureCurrentScore(), false);
  assert.match(app.elScoreStatus.textContent, /typo/);
  assert.equal(app.ensureCurrentScore(), false);
  app.elScoreTextarea.value = "tempo 120\ntrack p ch=0 program=0\nc4";
  assert.equal(app.ensureCurrentScore(), true);
  assert.equal(synth.channelProgram(0), 0);
  const longScore = "session 1\ntempo 0 120\nend 600\ntrack keys 0 0:0\nnote 0 1 C4 90";
  assert.equal(synth.loadScore(longScore), 300);
  assert.equal(synth.exportSongWav(), null);
  assert.match(synth.lastError(), /300 s/);
});

test("offline WAV and sequenced live output use the same patch and curves", async (t) => {
  const synth = await synthFor(t);
  const score = `session 1
tempo 0 105
track pulse 0 0:5
patch op2.ratio=2.3 op2.level=1.5
curve pan 0=12 1=110
note 0 1 C4 94`;
  assert.ok(synth.loadScore(score) > 0, synth.lastError());
  synth.seqPlay();
  const left = new Float32Array(8192);
  const right = new Float32Array(left.length);
  synth.renderPlanar(left, right);
  assert.ok(left.some((v) => Math.abs(v) > 0.001));
  const position = synth.seqPositionSec();
  synth.setPatch(0, 0, 81, { gain: 0 });
  const bytes = synth.exportSongWav(false);
  assert.equal(synth.seqPositionSec(), position);
  const pcm = new DataView(bytes.buffer, bytes.byteOffset + 44);
  for (let i = 0; i < left.length; i++) {
    assert.ok(Math.abs(pcm.getInt16(4 * i, true) - left[i] * 32767) <= 1);
    assert.ok(Math.abs(pcm.getInt16(4 * i + 2, true) - right[i] * 32767) <= 1);
  }
});

test("room changes wait for silence and the complete live tail matches the WAV", async (t) => {
  const synth = await synthFor(t);
  const score = `session 1
tempo 0 120
track mark 0 0:5 reverb=108 chorus=0
patch release=0.04
note 0 0.25 C5 112`;
  const rate = synth.sampleRate;
  assert.equal(synth.loadScore(score), 0.125);
  assert.throws(() => synth.setRoom(Infinity, 0.5), RangeError);
  assert.throws(() => synth.setRoom(0.8, -1), RangeError);
  assert.ok(synth.roomChangeReady());
  synth.setRoom(0.96, 0.28);
  const bytes = synth.exportSongWav(false);
  const frames = Math.ceil((0.125 + 4) * rate);
  assert.equal(bytes.length, 44 + frames * 4);
  const pcm = new DataView(bytes.buffer, bytes.byteOffset + 44);
  synth.seqPlay();
  assert.throws(() => synth.setRoom(0.25, 0.54), /Stop playback/);
  const left = new Float32Array(frames);
  const right = new Float32Array(frames);
  synth.renderPlanar(left, right);
  assert.equal(synth.seqIsPlaying(), false);
  for (let i = 0; i < frames; i++) {
    assert.ok(Math.abs(pcm.getInt16(4 * i, true) - left[i] * 32767) <= 1);
    assert.ok(Math.abs(pcm.getInt16(4 * i + 2, true) - right[i] * 32767) <= 1);
  }
  const energy = (audio, start, end) => audio.subarray(start * rate, end * rate)
    .reduce((sum, v) => sum + v * v, 0);
  const late = energy(left, 0.8, 1.4);
  assert.ok(late > 1e-6 && energy(left, 3.9, 4.1) < late * 1e-4);
  assert.ok(synth.roomChangeReady());
  synth.setRoom(0.25, 0.54);
  synth.seqPlay();
  synth.renderPlanar(left, right);
  assert.ok(energy(left, 0.8, 1.4) < late * 0.5);
  synth.seqPlay();
  synth.renderPlanar(left.subarray(0, rate * 0.3), right.subarray(0, rate * 0.3));
  synth.seqStop();
  assert.equal(synth.roomChangeReady(), false);
  assert.throws(() => synth.setRoom(0.78, 0.38), /Stop playback/);
});

test("offline worker keeps the chosen hall, normalized headroom and source format", async (t) => {
  // Run the module worker entry point with a local message port on Node.
  const synth = await synthFor(t);
  const input = {
    sampleRate: synth.sampleRate, wasm, room: [0.25, 0.54],
    gain: 0.65, reverb: 0.83, chorus: 0.1,
    score: "session 1\ntrack bell 0 0:5 reverb=98\nnote 0 0.5 C4 120",
  };
  let result;
  globalThis.self = { postMessage(data) { result = data; } };
  t.after(() => { delete globalThis.self; });
  await import("../../web/render-worker.js");
  await self.onmessage({ data: input });
  assert.ok(result.wav, result.error);
  synth.setRoom(...input.room);
  synth.setMasterGain(input.gain);
  synth.setReverbMix(input.reverb);
  synth.setChorusMix(input.chorus);
  synth.loadScore(input.score);
  assert.deepEqual(result.wav, synth.exportSongWav(true));
  const pcm = new Int16Array(result.wav.buffer, result.wav.byteOffset + 44);
  const peak = pcm.reduce((highest, sample) => Math.max(highest, Math.abs(sample)), 0) / 32767;
  assert.ok(peak > 0.1 && peak <= 10 ** (-1.5 / 20) + 1 / 32767);
  // A one-beat note in format 0. An imported MIDI file supersedes the text.
  const midi = new Uint8Array([
    77, 84, 104, 100, 0, 0, 0, 6, 0, 0, 0, 1, 0, 96,
    77, 84, 114, 107, 0, 0, 0, 12,
    0, 144, 60, 90, 96, 128, 60, 0, 0, 255, 47, 0,
  ]);
  await self.onmessage({ data: { ...input, midi, score: "invalid" } });
  assert.ok(result.wav, result.error);
  assert.ok(synth.loadSmf(midi) > 0);
  assert.deepEqual(result.wav, synth.exportSongWav(true));
  await self.onmessage({ data: { ...input, score: "session 1\ninvalid" } });
  assert.ok(result.error && !result.wav);
});

test("the concert score loads into the editor for offline audition without starting audio", async (t) => {
  const synth = await synthFor(t);
  const app = Object.create(SoundHallStudioApp.prototype);
  let click;
  const button = {
    disabled: true, classList: { toggle() {} },
    addEventListener(event, fn) { if (event === "click") click = fn; },
  };
  Object.assign(app, {
    demoButtons: [button], elScoreTextarea: { value: "in progress" },
    importedMidi: new Uint8Array(4), scoreDirty: false, setScoreStatus() {},
  });
  t.mock.method(globalThis, "fetch", async url => ({ ok: true, text: () => readFile(url, "utf8") }));
  await app.prepareConcertScore(button);
  assert.equal(button.disabled, false);
  assert.equal(app.elScoreTextarea.value, "in progress");
  click();
  assert.equal(app.scoreDirty, true);
  assert.equal(app.importedMidi, null);
  const seconds = synth.loadScore(app.elScoreTextarea.value);
  assert.ok(seconds > 98 && seconds < 99, synth.lastError());
  assert.equal(synth.seqIsPlaying(), false);
});
