//! Physical model of an acoustic grand piano.
//!
//! The piano is built from its physical parts rather than from filters that imitate its
//! sound:
//!
//! * [`note`]: the strings of one key as a bank of exact modes. Every partial has its own
//!   stiff-string (inharmonic) frequency and its own decay; the two or three unison strings
//!   are coupled through the bridge, which yields the real piano's double decay and beating;
//!   each string also vibrates in a second (horizontal) polarisation.
//! * The hammer is a mass hitting the strings through nonlinear felt (`F = K·δ^p`), solved
//!   together with the string modes at 4× oversampling, so tone and loudness follow from
//!   hammer speed instead of from a velocity curve.
//! * [`soundboard`]: one shared soundboard for all keys, a long, dense modal impulse
//!   response (two microphone positions) applied by FFT convolution, plus the sympathetic
//!   strings of [`sympathetic`] and the pedal and damper mechanics.
//! * [`params`]: per-key scale data of a 2.7 m concert grand (string lengths, tensions,
//!   inharmonicity, hammer masses and felt stiffness, measured decay times, stretch tuning).
//! * [`measured`]: the spectral balance of a real grand, measured on recordings and applied
//!   to the modes through the instrument-neutral [`crate::dsp::profile::SpectralProfile`].

pub mod measured;
pub mod note;
pub mod params;
pub mod soundboard;
pub mod sympathetic;

pub use note::PianoNote;
pub use params::{NoteParams, PianoVoicing};
pub use soundboard::Soundboard;
pub use sympathetic::SympatheticStrings;
