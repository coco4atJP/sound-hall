/**
 * Zero-dependency ESM wrapper for loading `sound_hall_wasm.wasm`
 * in browsers (AudioContext / AudioWorklet) and Node.js.
 */
export class SoundHallWasm {
  constructor(instance, sampleRate = 44100, maxVoices = 64) {
    this.exports = instance.exports;
    this.sampleRate = sampleRate;
    this.ptr = this.exports.sh_engine_new(sampleRate, maxVoices);
    this._planarFrames = 256;
    this._leftPtr = this.exports.sh_alloc(this._planarFrames * 4);
    this._rightPtr = this.exports.sh_alloc(this._planarFrames * 4);
    this._encoder = new TextEncoder();
    this._decoder = new TextDecoder();
    if (!this.ptr || !this._leftPtr || !this._rightPtr) {
      if (this._leftPtr) this.exports.sh_free(this._leftPtr, this._planarFrames * 4);
      if (this._rightPtr) this.exports.sh_free(this._rightPtr, this._planarFrames * 4);
      if (this.ptr) this.exports.sh_engine_free(this.ptr);
      this.ptr = 0;
      this._leftPtr = 0;
      this._rightPtr = 0;
      this._planarFrames = 0;
      throw new Error("SoundHallWasm: failed to allocate WASM engine buffers");
    }
  }

  static async instantiate(wasmBytes, sampleRate = 44100, maxVoices = 64) {
    const { instance } = await WebAssembly.instantiate(wasmBytes, {});
    return new SoundHallWasm(instance, sampleRate, maxVoices);
  }

  static async loadUrl(url, sampleRate = 44100, maxVoices = 64) {
    const res = await fetch(url);
    if (!res.ok) {
      throw new Error(`Failed to load WASM from ${url}: HTTP ${res.status} ${res.statusText}`);
    }
    const bytes = await res.arrayBuffer();
    return SoundHallWasm.instantiate(bytes, sampleRate, maxVoices);
  }

  noteOn(channel, note, velocity = 100) {
    if (!this.ptr) return;
    this.exports.sh_note_on(this.ptr, channel & 0x0f, note & 0x7f, velocity & 0x7f);
  }

  noteOff(channel, note) {
    if (!this.ptr) return;
    this.exports.sh_note_off(this.ptr, channel & 0x0f, note & 0x7f);
  }

  programChange(channel, program) {
    if (!this.ptr) return;
    this.exports.sh_program_change(this.ptr, channel & 0x0f, program & 0x7f);
  }

  controlChange(channel, cc, value) {
    if (!this.ptr) return;
    this.exports.sh_control_change(this.ptr, channel & 0x0f, cc & 0x7f, value & 0x7f);
  }

  /** Bank Select (CC 0) + Program Change: bank 0 = General MIDI, bank 1 = 和楽器. */
  bankProgramChange(channel, bank, program) {
    this.controlChange(channel, 0, bank);
    this.programChange(channel, program);
  }

  /** Query a preset's editable ranges and defaults, optionally after proposed edits. */
  patchInfo(bank, program, parameters = {}) {
    return this._withPatch(bank, program, parameters, (buf, len) => {
      const size = this.exports.sh_patch_info(this.ptr, bank, program, buf, len);
      if (!size) throw new Error(this.lastError());
      const ptr = this.exports.sh_patch_info_ptr(this.ptr);
      return JSON.parse(this._decoder.decode(new Uint8Array(this.exports.memory.buffer, ptr, size)));
    });
  }

  /** Replace a live channel's patch for subsequent notes. Use .shp for saved edits. */
  setPatch(channel, bank, program, parameters = {}) {
    if (!Number.isInteger(channel) || channel < 0 || channel > 15 || channel === 9) {
      throw new RangeError("Expected a melodic channel (0–15 except 9)");
    }
    this._withPatch(bank, program, parameters, (buf, len) => {
      if (!this.exports.sh_set_patch(this.ptr, channel, bank, program, buf, len)) {
        throw new Error(this.lastError());
      }
    });
  }

  _withPatch(bank, program, parameters, run) {
    if (!this.ptr) throw new Error("SoundHallWasm is disposed");
    for (const id of [bank, program]) {
      if (!Number.isInteger(id) || id < 0 || id > 127) {
        throw new RangeError("Expected integer bank and program numbers in 0–127");
      }
    }
    if (!parameters || typeof parameters !== "object" || Array.isArray(parameters)) {
      throw new TypeError("Expected a parameter object");
    }
    // Use the same order as a session patch line (e.g. osc1_wave before osc1_width).
    const edits = Object.keys(parameters).sort().map((key) => {
      const value = parameters[key];
      if (!/^[a-zA-Z0-9_.]+$/.test(key) || !Number.isFinite(value)) {
        throw new TypeError(`Invalid patch assignment for ${key}`);
      }
      return `${key}=${value}`;
    });
    const bytes = this._encoder.encode(edits.join(" "));
    if (!bytes.length) return run(0, 0);
    if (bytes.length > 16384) throw new RangeError("Patch exceeds 16 KiB");
    const buf = this.exports.sh_alloc(bytes.length);
    if (!buf) throw new Error("SoundHallWasm: patch buffer allocation failed");
    try {
      new Uint8Array(this.exports.memory.buffer, buf, bytes.length).set(bytes);
      return run(buf, bytes.length);
    } finally {
      this.exports.sh_free(buf, bytes.length);
    }
  }

  pitchBend(channel, value14Bit = 8192) {
    if (!this.ptr) return;
    this.exports.sh_pitch_bend(this.ptr, channel & 0x0f, value14Bit & 0x3fff);
  }

  allNotesOff() {
    if (!this.ptr) return;
    this.exports.sh_all_notes_off(this.ptr);
  }

  reset() {
    if (!this.ptr) return;
    this.exports.sh_reset(this.ptr);
  }

  setMasterGain(gain) {
    if (!this.ptr) return;
    this.exports.sh_set_master_gain(this.ptr, gain);
  }

  setReverbMix(mix) {
    if (!this.ptr) return;
    this.exports.sh_set_reverb_mix(this.ptr, mix);
  }

  roomChangeReady() {
    return !!this.ptr && this.exports.sh_room_change_ready(this.ptr) !== 0;
  }

  /** Prepare a hall while stopped, never from an audio callback. */
  setRoom(size, damp) {
    if (!this.ptr) throw new Error("SoundHallWasm is disposed");
    if (!Number.isFinite(size) || size < 0.1 || size > 0.96 ||
        !Number.isFinite(damp) || damp < 0 || damp > 0.95) {
      throw new RangeError("Expected room size 0.10..0.96 and damping 0..0.95");
    }
    if (!this.exports.sh_set_room(this.ptr, size, damp)) throw new Error(this.lastError());
  }

  setChorusMix(mix) {
    if (!this.ptr) return;
    this.exports.sh_set_chorus_mix(this.ptr, mix);
  }

  activeVoices() {
    if (!this.ptr) return 0;
    return this.exports.sh_active_voices(this.ptr);
  }

  loadDemo(demoIndex) {
    if (!this.ptr) return -1;
    return this.exports.sh_load_demo(this.ptr, demoIndex >>> 0);
  }

  loadScore(scoreText) {
    if (!this.ptr) return -1;
    const bytes = this._encoder.encode(scoreText);
    if (bytes.length === 0) return -1;
    const bufPtr = this.exports.sh_alloc(bytes.length);
    if (!bufPtr) throw new Error("SoundHallWasm: score buffer allocation failed");
    try {
      new Uint8Array(this.exports.memory.buffer, bufPtr, bytes.length).set(bytes);
      return this.exports.sh_load_score(this.ptr, bufPtr, bytes.length);
    } finally {
      this.exports.sh_free(bufPtr, bytes.length);
    }
  }

  loadSmf(midiUint8Array) {
    if (!this.ptr || !midiUint8Array || midiUint8Array.length === 0) return -1;
    const len = midiUint8Array.length;
    const bufPtr = this.exports.sh_alloc(len);
    if (!bufPtr) throw new Error("SoundHallWasm: MIDI buffer allocation failed");
    try {
      new Uint8Array(this.exports.memory.buffer, bufPtr, len).set(midiUint8Array);
      return this.exports.sh_load_smf(this.ptr, bufPtr, len);
    } finally {
      this.exports.sh_free(bufPtr, len);
    }
  }

  lastError() {
    if (!this.ptr) return "";
    const len = this.exports.sh_last_error_len(this.ptr);
    if (!len) return "";
    const ptr = this.exports.sh_last_error_ptr(this.ptr);
    return this._decoder.decode(new Uint8Array(this.exports.memory.buffer, ptr, len));
  }

  seqPlay() {
    if (!this.ptr) return;
    this.exports.sh_seq_play(this.ptr);
  }

  seqPause() {
    if (!this.ptr) return;
    this.exports.sh_seq_pause(this.ptr);
  }

  seqStop() {
    if (!this.ptr) return;
    this.exports.sh_seq_stop(this.ptr);
  }

  seqSeek(timeSec) {
    if (!this.ptr) return;
    this.exports.sh_seq_seek(this.ptr, timeSec);
  }

  seqIsPlaying() {
    if (!this.ptr) return false;
    return this.exports.sh_seq_is_playing(this.ptr) !== 0;
  }

  seqPositionSec() {
    if (!this.ptr) return 0;
    return this.exports.sh_seq_position_sec(this.ptr);
  }

  seqDurationSec() {
    if (!this.ptr) return 0;
    return this.exports.sh_seq_duration_sec(this.ptr);
  }

  activeNotesLow() {
    if (!this.ptr) return 0n;
    return BigInt.asUintN(64, this.exports.sh_active_notes_low(this.ptr));
  }

  activeNotesHigh() {
    if (!this.ptr) return 0n;
    return BigInt.asUintN(64, this.exports.sh_active_notes_high(this.ptr));
  }

  isNoteActive(note) {
    if (!this.ptr || note < 0 || note > 127) return false;
    if (note < 64) {
      return (this.activeNotesLow() & (1n << BigInt(note))) !== 0n;
    }
    return (this.activeNotesHigh() & (1n << BigInt(note - 64))) !== 0n;
  }

  channelProgram(ch) {
    if (!this.ptr) return 0;
    return this.exports.sh_channel_program(this.ptr, ch & 0x0f);
  }

  channelBank(ch) {
    if (!this.ptr || !this.exports.sh_channel_bank) return 0;
    return this.exports.sh_channel_bank(this.ptr, ch & 0x0f);
  }

  channelActivity(ch) {
    if (!this.ptr) return 0;
    return this.exports.sh_channel_activity(this.ptr, ch & 0x0f);
  }

  channelLastNote(ch) {
    if (!this.ptr) return 60;
    return this.exports.sh_channel_last_note(this.ptr, ch & 0x0f);
  }

  /** Render the score plus four seconds of tail. Normalization targets −16 LUFS
   * under a −1.5 dBTP estimated ceiling. Pass false for the live mix level. */
  exportSongWav(normalize = true) {
    if (!this.ptr) return null;
    const len = this.exports.sh_render_song_wav(this.ptr, normalize ? 1 : 0);
    if (!len) return null;
    const ptr = this.exports.sh_wav_ptr(this.ptr);
    const copy = new Uint8Array(this.exports.memory.buffer, ptr, len).slice();
    if (this.exports.sh_wav_clear) {
      this.exports.sh_wav_clear(this.ptr);
    }
    return copy;
  }

  _f32Memory() {
    const buf = this.exports.memory.buffer;
    if (this._memBuf !== buf) {
      this._memBuf = buf;
      this._memF32 = new Float32Array(buf);
    }
    return this._memF32;
  }

  renderPlanar(leftOut, rightOut) {
    if (!this.ptr) return;
    const frames = Math.min(leftOut.length, rightOut.length);
    if (frames <= 0) return;

    if (frames > this._planarFrames) {
      const nextLeft = this.exports.sh_alloc(frames * 4);
      const nextRight = this.exports.sh_alloc(frames * 4);
      if (!nextLeft || !nextRight) {
        if (nextLeft) this.exports.sh_free(nextLeft, frames * 4);
        if (nextRight) this.exports.sh_free(nextRight, frames * 4);
        throw new Error("SoundHallWasm: failed to grow planar audio buffers");
      }
      this.exports.sh_free(this._leftPtr, this._planarFrames * 4);
      this.exports.sh_free(this._rightPtr, this._planarFrames * 4);
      this._planarFrames = frames;
      this._leftPtr = nextLeft;
      this._rightPtr = nextRight;
    }

    this.exports.sh_render_planar(this.ptr, this._leftPtr, this._rightPtr, frames);
    const mem = this._f32Memory();
    const lOff = this._leftPtr >>> 2;
    const rOff = this._rightPtr >>> 2;
    leftOut.set(mem.subarray(lOff, lOff + frames));
    rightOut.set(mem.subarray(rOff, rOff + frames));
  }

  dispose() {
    if (this.ptr) {
      if (this._leftPtr) this.exports.sh_free(this._leftPtr, this._planarFrames * 4);
      if (this._rightPtr) this.exports.sh_free(this._rightPtr, this._planarFrames * 4);
      this.exports.sh_engine_free(this.ptr);
      this.ptr = 0;
      this._leftPtr = 0;
      this._rightPtr = 0;
      this._planarFrames = 0;
    }
  }
}
