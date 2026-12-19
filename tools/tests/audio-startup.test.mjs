// Run with: node --test tools/tests/audio-startup.test.mjs
import assert from "node:assert/strict";
import { test } from "node:test";

globalThis.window = { addEventListener() {} };
const { SoundHallStudioApp } = await import("../../web/app.js");
const { SoundHallWasm } = await import("../../web/sound-hall.js");

function defer() {
  let resolve;
  const promise = new Promise((done) => { resolve = done; });
  return { resolve, promise };
}

function setup(t) {
  const contexts = [];
  const synths = [];
  const app = Object.assign(Object.create(SoundHallStudioApp.prototype), {
    elStatusEngine: {},
    elScoreTextarea: { value: "test score" },
    sliderVolume: { value: 50 },
    sliderReverb: { value: 10 },
    sliderChorus: { value: 20 },
    selectedBank: 1,
    selectedProgram: 4,
    updateTimelineReadout() {},
  });
  function node() {
    return { connect() {}, disconnect() { this.disconnected = true; } };
  }
  t.mock.method(SoundHallWasm, "instantiate", async (_bytes, rate) => {
    const synth = {
      rate,
      dispose() { this.disposed = true; },
      loadDemo() {},
      loadScore(score) { this.score = score; },
      bankProgramChange(...args) { this.preset = args; },
      setRoom(...args) { this.room = args; },
      setMasterGain() {},
      setReverbMix() {},
      setChorusMix() {},
    };
    synths.push(synth);
    return synth;
  });
  window.AudioContext = class {
    constructor() {
      this.sampleRate = 48000;
      this.state = "suspended";
      contexts.push(this);
    }
    createAnalyser() { return this.analyser = { ...node(), frequencyBinCount: 1024 }; }
    createScriptProcessor() { return this.processor = node(); }
    async resume() { this.state = "running"; }
    async close() { this.state = "closed"; }
  };
  const fresh = new ArrayBuffer(8);
  t.mock.method(globalThis, "fetch", async () => ({ ok: true, arrayBuffer: async () => fresh }));
  return { app, contexts, synths, fresh };
}

test("HTTP errors close the temporary context, and the next attempt can start", async (t) => {
  const { app, contexts } = setup(t);
  fetch.mock.mockImplementationOnce(async () => ({ ok: false, status: 503 }));
  await assert.rejects(app.ensureAudioStarted(), /HTTP 503/);
  assert.equal(contexts[0].state, "closed");
  assert.equal(app.audioCtx, undefined);
  const synth = await app.ensureAudioStarted();
  assert.equal(contexts[1].state, "running");
  assert.deepEqual(synth.preset, [0, 1, 4]);
  assert.equal(synth.score, "test score");
});

test("unusable WASM bytes are not cached, and a fresh download succeeds", async (t) => {
  const { app, contexts, fresh } = setup(t);
  fetch.mock.mockImplementationOnce(async () => ({
    ok: true, arrayBuffer: async () => new ArrayBuffer(1),
  }));
  SoundHallWasm.instantiate.mock.mockImplementationOnce(async () => {
    throw new WebAssembly.CompileError("invalid bytes");
  });
  await assert.rejects(app.ensureAudioStarted(), WebAssembly.CompileError);
  assert.equal(contexts[0].state, "closed");
  assert.equal(app.wasmBytes, undefined);
  await app.ensureAudioStarted();
  assert.equal(fetch.mock.callCount(), 2);
  assert.equal(app.wasmBytes, fresh);
});

test("late offline preload cannot replace a live engine or its status", async (t) => {
  const { app } = setup(t);
  const pending = defer();
  const offline = { dispose() { this.disposed = true; } };
  SoundHallWasm.instantiate.mock.mockImplementationOnce(async () => pending.promise);
  const preload = app.preloadWasm();
  while (!SoundHallWasm.instantiate.mock.callCount()) await Promise.resolve();
  const live = await app.ensureAudioStarted();
  pending.resolve(offline);
  await preload;
  assert.equal(app.synth, live);
  assert.equal(live.rate, 48000);
  assert.equal(offline.disposed, true);
  assert.equal(app.elStatusEngine.textContent, "Running (48.0 kHz)");
});

test("a rejected resume disposes only the staged synth and preserves offline use", async (t) => {
  const { app, contexts, synths } = setup(t);
  await app.preloadWasm();
  const offline = app.synth;
  t.mock.method(window.AudioContext.prototype, "resume", async () => { throw new Error("denied"); });
  await assert.rejects(app.ensureAudioStarted(), /denied/);
  assert.equal(app.synth, offline);
  assert.equal(offline.disposed, undefined);
  assert.equal(synths[1].disposed, true);
  assert.equal(contexts[0].state, "closed");
  assert.equal(contexts[0].analyser.disconnected, true);
  assert.equal(contexts[0].processor.onaudioprocess, null);
  window.AudioContext.prototype.resume.mock.restore();
  assert.equal((await app.ensureAudioStarted()).rate, 48000);
  assert.equal(offline.disposed, true);
});

test("simultaneous start calls share one live context and one synth", async (t) => {
  const { app, contexts, synths } = setup(t);
  const [a, b] = await Promise.all([app.ensureAudioStarted(), app.ensureAudioStarted()]);
  assert.equal(a, b);
  assert.equal(contexts.length, 1);
  assert.equal(synths.length, 1);
});

test("starting the audio context retains the selected room from the offline studio", async (t) => {
  const { app } = setup(t);
  app.room = "symphonic";
  await app.preloadWasm();
  assert.deepEqual(app.synth.room, [0.96, 0.28]);
  const live = await app.ensureAudioStarted();
  assert.deepEqual(live.room, [0.96, 0.28]);
});
