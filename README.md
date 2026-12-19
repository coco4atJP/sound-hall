# SoundHall (`sound-hall`)

[![CI](https://github.com/coco4atJP/sound-hall/actions/workflows/ci.yml/badge.svg)](https://github.com/coco4atJP/sound-hall/actions/workflows/ci.yml)

SoundHall は、人と Agent が同じ譜面を編集して使える Rust / WebAssembly の作曲・音色設計ツールです。外部クレートも音声サンプルも使わず、ピアノの弦や響板、管や打楽器の物理モデルから、FM、加算合成、減算合成までを組み合わせます。

GM 128 音色、和楽器 23 音色、オーケストラ 28 音色、ジャズ 24 音色の **計 203 音色**と、標準ドラムキットの **47 打音**を収録しています。各メロディー音色を出発点に、トラックごとに独立したパッチを設計できます。

## Agent で曲を作る

```bash
cargo build --release --workspace
hall=./target/release/sound-hall
"$hall" agent render web/scores/tide_of_stars.shp --room-size 0.96 --damp 0.28 --master transparent --target-lufs -17 --peak-db -2 -o tide.wav
"$hall" agent patch 0:5
"$hall" agent check examples/harbor_lights.shp
"$hall" agent render examples/harbor_lights.shp --target-lufs -16 -o harbor.wav
"$hall" agent render examples/phase_garden.shp --target-lufs -16 -o garden.wav
```

- [星の潮](web/scores/tide_of_stars.shp) は 13 パートの管弦楽曲です。[舞台の奥行きと会場の設定](docs/agent.md#管弦楽を立体的に録る)を使い、冒頭のピアノから全奏、余韻までを書き出します。
- [Harbor Lights](examples/harbor_lights.shp) では、ピアノのペダルと管楽器のベンドを拍ごとに指定し、マリンバの旋律を別の音色で繰り返します。
- [Phase Garden](examples/phase_garden.shp) では、FM の変調とフィルターを発音中に動かし、同じ音型を移調・ディレイして重ねます。
- [セッション記法と CLI](docs/agent.md) に、クリップの組み立て方、音色パラメーターの調べ方、区間試聴、ラウドネスを揃えた比較、JSON の読み方をまとめました。Web Studio でも「水紋」から編集を始められます。
- [参照音からのパッチ探索](docs/patch-search.md) では、短い WAV と同じ演奏を用意し、指定した計算予算の中で音色を調整します。探索用スクリプトには Python 3.9 以上を使います。

従来の MIDI と .shs にも対応しています。音量・定位・センドを明示したときの挙動や発振器の改良により、同じ譜面でも以前のバージョンと音が変わる場合があります。

## 主な特徴

- **ゼロ依存（Zero External Dependencies）**: Rust 標準ライブラリ（`std`）のみで構成され、`aarch64`/`x86_64` ネイティブと `wasm32-unknown-unknown` の両方でビルド可能。
- **ゼロサンプル（Zero PCM Samples）**: Wave/SoundFont ファイル不要。コードと計算のみで音を鳴らすためバイナリもメモリも超軽量。
- **8つの統一合成エンジン ＋ 専用物理ドラムエンジン**:
  1. `PluckedString` — Extended Karplus-Strong デジタル導波管（4点エルミート補間・ピック位置コム・剛性分散オールパス・シタール/三味線用バズ非線形・ボディ共鳴器）
  2. `HammeredString` — 物理モデルのグランドピアノ（`piano` モジュール）。弦の各倍音を実機の典型値に基づく非調和周波数 `f_n = n·f0·√(1+Bn²)` と周波数依存の減衰を持つモードとして解き、同じ鍵の 1〜3 本のユニゾン弦をブリッジで結合して固有値問題から「速い初期減衰＋長い余韻（二段減衰）」とうなりを生成（駒からの損失はどの倍音にも等しく働き、ユニゾンの調律ずれは調律師と同じく「うなりの速さ（Hz）」で揃えるので、高音でも弦どうしが打ち消し合って音が短く切れない。ハンマーは各弦に少しずつ違う強さで当たる）。減衰（駒への損失・余韻・高い倍音の減衰）、非調和性、各倍音の音量バランス、高音域の打鍵で鳴る胴の「コツッ」という音は、実機の録音に鍵ごとに合わせ込んである（Salamander Grand Piano V3、Alexander Holm 作、CC-BY 3.0。手順は `tools/piano-fit/`）。倍音バランスは鍵・強さ・周波数ごとの補正表 `dsp::profile::SpectralProfile` として持ち、モードや倍音で鳴らす他の楽器にもそのまま使える。弦の水平振動成分、非線形・ヒステリシス付きフェルトハンマー（`F = K·(δ^p + α·d(δ^p)/dt)`、フェルトの粘弾性で打鍵直後の高音成分が強打ほど伸びる。ハンマー質量との接触を 4 倍オーバーサンプリングで積分）、張力変動によるファントム倍音、ハンマーの運動量に比例するキーベッドの打撃音とハンマー・弦の衝突音、ダンパー音、同じ鍵の連打は鳴っている弦をそのまま打ち直す。響板は 1 枚の板の共通モードを 4 つの駆動点（低音側〜高音側の駒）から見た応答で、鍵の位置に応じて音色と左右の定位がなめらかに変わる。ペダル時は 88 本の弦が共鳴（グランドピアノ・ホンキートンク等）
  3. `BowedString` — ヘルムホルツ運動の帯域制限ノコギリ波（弓圧で角の丸みが変化）＋スリップ同期ロジンノイズ＋弦ループ＋ヴァイオリン族ボディモード（A0/B1−/B1+・ブリッジヒル、楽器サイズでスケール）＋人間的ビブラート（遅延開始・揺らぎ）＋4人セクション（個別の音程・ビブラート・弓のタイミング・ステレオ配置）
  4. `WindBore` — 管楽器モデル（発音体別の非線形圧力-流量励振: 非対称なリード/リップのフローパルスが息圧で細く飽和し倍音を伸ばす→軽い共鳴管ループ→楽器別ボイシング: 息圧で開くスペクトル〈金管の「ブラス感」〉・ベル放射ハイパス・息圧/音域で中心周波数とQが動く動的フォルマント。息圧に追従する持続的なブレスト・タービュランスとアタックのシフ/リップバズ。エッジトーン `FluteJet`・円筒奇数倍音/円錐 `SingleReed`・`DoubleReed`・金管 `LipReed`）
  5. `ModalPercussion` — 最大10モード並列2次共振器バンク＋ベロシティ連動マレットインパルス（マリンバ・ヴィブラフォン・ティンパニ・和太鼓等）
  6. `Fm4Op` — 4倍オーバーサンプリングの4オペレータ位相変調シンセ（2段のハーフバンド FIR、FM の遅延 17 フレーム、`Stack4` / `Dual2x2` / `ThreeToOne` / `Parallel`、フィードバック、固定周波数対応）
  7. `AdditiveOrgan` — ハモンド9ドローバー加算合成＋キークリック＋倍音パーカッション＋ロータリースピーカー＋オーバードライブ
  8. `FormantSubtractive` — 帯域制限ステップ・ランプ（BLEP/BLAMP）発振器（最大5ボイス SuperSaw）＋ Cytomic ZDF SVF フィルタ＋母音フォルマントバンク＋ピッチエンベロープ
  9. `DrumVoice` — 47種類 GM パーカッション専用物理合成（膜ピッチスイープ・スネアワイヤーノイズ・16部分音の金属シンバル群・チョークグループ対応）
- **共通の放射体（響板・胴）モデル（`dsp::radiator`）**: ピアノの響板とアコースティック弦楽器（ギター・アコースティックベース・ヴァイオリン族・ピチカート・ハープ・チェンバロ・ダルシマー・箏・シタール・バンジョー・三味線・和楽器バンクの弦楽器）の胴を、同じ仕組みで合成。板の振動モード密度・損失係数・平均応答の統計から数百〜千本超のモードを生成し、2 本のマイク位置での応答（低音は同相、高音ほど独立）をインパルス応答として分割 FFT 畳み込みで適用する。胴は約 350 Hz 以下を一体の空気の膨らみとして、それより上を不規則なモード場として放射し、単純なフィルタでは出ない「木の鳴り」と自然な左右の広がりが出る。
- **分割 FFT 畳み込み（`dsp::convolver`）**: 64 / 1024 / 8192 サンプルの 3 段非一様分割、左右 2 系統を 1 回の複素 FFT に詰め、2×2 の行列フィルタ（左右の入力 → 左右の出力）も同じコストで処理。長いブロックの計算は時間方向に均等に分散するので、音声コールバックに負荷の山ができない（遅延 64 サンプル）。
- **空間エフェクト & マスター**: 2タップ・クアドラチャ・ステレオコーラス ＋ 実寸のコンサートホールを音響計算した畳み込みホールリバーブ（`dsp::room`：鏡像法による初期反射〈壁の吸音・散乱〉＋帯域別 RT60 の拡散残響、舞台上の 2 音源 × 2 本のカーディオイドマイク、Room Size/Damp でホールの寸法と吸音が変わる）＋ サブソニック HPF ＋ ステレオリンク・ルックアヘッド・リミッター（-0.5 dBFS、閾値以下は完全に透明）。
- **音量・ダイナミクス校正**: 楽器ごとの短時間レベルを検査し、ベロシティで音量（pp→ff 約 9〜20 dB）と音色（弦・ハンマーの硬さ）が自然に変化。CC7/CC11 は GM 推奨の二乗カーブ＋スムージング。
- **和楽器バンク（Bank 1 / 23音色）**: GM の三味線・箏・尺八・太鼓に加え、琵琶・十七絃・津軽三味線・大正琴・楽箏・胡弓・篠笛・龍笛・能管・篳篥・笙・法螺貝・尺八（ムラ息）・長胴太鼓・締太鼓・大太鼓・小鼓・大鼓・当り鉦・拍子木・木魚・りん・鈴を、各楽器の音響（さわりの片側接触、膜・鉢のモード比、雅楽管の塩梅〈ピッチの滑り上げ〉、笙の自由簧、りんのうなり）から合成。MIDI の Bank Select（CC0=1）＋Program Change、または `.shs` の `program=篳篥` で選択。
- **オーケストラバンク（Bank 2 / 28音色）**: GM の基本オーケストラ楽器に加え、アルト/バス・フルート、オーボエ・ダモーレ、E♭/バス・クラリネット、コントラファゴット、ピッコロ・トランペット、コルネット、バス・トロンボーン、ユーフォニアム、ワーグナー・チューバ、ホルン・セクション、オーケストラ・ブラス、ストップド・ホルン、ヴァイオリン/ヴィオラ/チェロ/コントラバス各セクション、スピッカート、弱音器付きストリングス、チェロ/コントラバス・ピッツィカート、コンサート・バスドラム、コンサート・スネア、タムタム、クロタル、オーケストラ・チャイム、トライアングルを搭載（CC0=2）。
- **ジャズバンク（Bank 3 / 24音色）**: ジャズ・グランドピアノ、ウーリッツァー 200A、ローズ・スーツケース、ハモンド B3（888）、ジャズ・ファンク・クラビネット、フルアコ・ジャズギター、ジプシー・ジャズギター、ボサノバ・ガットギター、ウォーキング／スラップ・ウッドベース、ジャズ・エレクトリックベース、フリューゲルホルン、ハーマン／カップ・ミュート・トランペット、プランジャー・ミュート／バルブ・トロンボーン、ビッグバンド・ブラスセクション、サブトーン・テナー／ビバップ・アルトサックス、ジャズ・クラリネット、ジャズ・フルート、クロマチック・ハーモニカ、ジャズ・ヴィブラフォン（モーターON／ドライ）を搭載（CC0=3）。
- **MIDI / 独自テキストスコア対応**:
  - Standard MIDI File（`.mid`, Format 0 / 1）パーサー＆サンプル精度シーケンサー
  - 人間が読み書きできるマルチトラックテキストスコア（`.shs`）と7曲の内蔵デモ
  - クリップ、テンポマップ、トラックごとの音色と演奏制御を保存するセッション（`.shp`）

### GM 音色のエンジン内訳（物理モデル／意図的なシンセ音色）

GM Bank 0 の全 128 音色は、物理モデリング系 71 音色（`HammeredString` 4・`PluckedString` 20・`BowedString` 8・`WindBore` 24・`ModalPercussion` 15）と、シンセ系 57 音色（`FormantSubtractive` 37・`Fm4Op` 12・`AdditiveOrgan` 8）で構成されます。

- **物理モデル化した音色**: GM 61 Brass Section は LipReed の `WindBore` を 6 プレイヤーのセクション（デチューン・個別ビブラート・アタックの時間差・ステレオ配置・音量正規化）で合成。Jazz バンク #16 Big Band Brass Section も同じ 4 プレイヤーの `WindBore` セクションに変更しました。GM 4 Electric Piano 1（ローズ）は、長く鳴る基音と速く減衰する非調和なティン倍音を持つ `ModalPercussion` のティン＋トーンバー物理モデル（ベロシティ連動の硬いマレットと控えめなトレモロ付き）に変更しました。
- **意図的にシンセのまま残す音色**:
  - `FormantSubtractive`（37音色）: GM 52 Choir Aahs・53 Voice Oohs は声道フォルマントモデルとして維持（多人数合唱の物理モデルは対象外）。GM 54 Synth Voice・GM 62/63 Synth Brass 1/2 は名前どおりシンセとして維持。
  - `Fm4Op`（12音色）: GM 5 Electric Piano 2 は DX7 系 FM として維持（FM が正しいモデル）。
  - `AdditiveOrgan`（8音色）: GM 16〜23 のドローバー／リードオルガン系。

---

## ワークスペース構成

```text
sound-hall/
├── Cargo.toml
├── README.md
├── crates/
│   ├── sound-hall-core/   # コアDSP・8合成エンジン・GM 128音色+47ドラム・SMF/SHS/SHP・音声解析・WAV書き出し
│   ├── sound-hall-wasm/   # wasm32-unknown-unknown C-ABI バインディング & Web Audio AudioWorklet ラッパー
│   └── sound-hall-cli/    # CLIツール（楽器一覧・試聴・Agent API・MIDI/SHS/SHP→WAV変換・Webサーバー・ベンチマーク）
├── web/                   # ビジュアルWebアプリ (SoundHall Studio: 128音色ブラウザー・波形/FFT表示・鍵盤・スコアエディタ)
└── examples/
    ├── orchestral_showcase.shs
    └── japanese_ensemble.shs
```

---

## ビジュアル Web スタジオ (`web/`)

「星の潮（管弦楽譜）」を開き、大ホールを選んで「試聴用に合成」を押すと、13 パートをまとめて聴けます。ライブ合成が実時間に追いつかない端末でも、合成後は通常の WAV として再生・保存できます。

ブラウザ上で全203音色（GM 128＋和楽器 23＋オーケストラ 28＋ジャズ 24）＋47ドラムの試奏、リアルタイム・オシロスコープ＆64バンド FFT スペクトル表示、16チャンネル MIDI マトリクス、`.shs` / `.shp` ライブスコア編集、`.mid` ドラッグ＆ドロップ再生、ブラウザ内 `.wav` エクスポートが行える Web アプリを同梱しています。

```bash
# 内蔵HTTPサーバーで Web スタジオを起動 (デフォルト: http://127.0.0.1:8080)
./target/release/sound-hall serve --port 8080
```

---

## CLI の使い方

### クローンとビルド

```bash
git clone https://github.com/coco4atJP/sound-hall.git
cd sound-hall
cargo build --release --workspace
```

### 楽器・ドラム一覧と詳細確認

```bash
# GM全128音色の一覧を表示
./target/release/sound-hall list

# ファミリーやキーワード（日本語/英語/プログラム番号）で絞り込み
./target/release/sound-hall list --family Ethnic
./target/release/sound-hall list --search 尺八

# 各拡張バンクの一覧
./target/release/sound-hall list --wagakki     # 和楽器バンク (Bank 1 / 23音色)
./target/release/sound-hall list --orchestra   # オーケストラバンク (Bank 2 / 28音色)
./target/release/sound-hall list --jazz        # ジャズバンク (Bank 3 / 24音色)

# GM標準ドラムキット47音色を表示
./target/release/sound-hall list --drums

# 楽器の詳細パラメータを確認
./target/release/sound-hall info 0
./target/release/sound-hall info shakuhachi
```

### 単音・和音・内蔵デモの試聴 / WAV 書き出し

```bash
# 単音プレビュー（--play で即座に再生、--out でWAV出力）
./target/release/sound-hall note "Acoustic Grand Piano" C4 --duration 1.5 --out piano.wav
./target/release/sound-hall note 77 D4 --duration 2.0 --play

# 和音（アルペジオ付き）
./target/release/sound-hall chord 46 C4,E4,G4,B4 --arpeggio 0.06 --out harp.wav

# 内蔵デモ一覧とレンダリング / 再生
./target/release/sound-hall demo list
./target/release/sound-hall demo orchestra -o orchestra.wav
./target/release/sound-hall demo wagakki --play
./target/release/sound-hall demo gagaku --play     # 雅楽（笙・篳篥・龍笛・楽箏）
./target/release/sound-hall demo matsuri --play    # 祭囃子（篠笛・締太鼓・長胴太鼓・当り鉦・津軽三味線）
./target/release/sound-hall note 篠笛 G5 --play

# ヒューマナイズ（タイミング揺らぎ・ベロシティ変化・和音ロール・フレーズCC11）で
# 人間らしい表情を付加。既定はOFF、--humanize のみで amount=0.5、シード固定で再現可能
./target/release/sound-hall demo orchestra -o orchestra_dry.wav
./target/release/sound-hall demo orchestra --humanize -o orchestra_humanized.wav
./target/release/sound-hall render song.mid -o song_humanized.wav --humanize 0.8 --humanize-seed 42
```

### `.mid` / `.shs` ファイルのレンダリング・再生とベンチマーク

```bash
# スコア (.shs) または MIDI (.mid) を WAV にレンダリング
./target/release/sound-hall render examples/japanese_ensemble.shs -o japanese.wav --normalize
./target/release/sound-hall render song.mid -o song.wav --sample-rate 48000 --reverb 0.35

# 即時再生（macOS では afplay を使用）
./target/release/sound-hall play examples/orchestral_showcase.shs

# DSP パフォーマンスベンチマーク（32ボイス持続同時発音・検証済みアクティブボイス数表示）
./target/release/sound-hall benchmark --voices 32 --seconds 10
```

---

## `.shs` (SoundHall Score) 記法

```text
tempo 94

track Koto ch=0 program=107 vol=102 pan=44 rev=42
o4 l8 q8 v92
d8 e8 f8 a8 >d4< a8 f8 | [d a >d<]1

track Drums ch=9 vol=96 pan=64 rev=24
l8 v90
([36,42]8 42:8 [38,42]8 42:8)*2
```

- `tempo <BPM>`: テンポ設定
- `track <name> ch=<0-15> program=<0-127|名前> bank=<0|1|2|3> vol=<0-127> pan=<0-127> rev=<0-127> cho=<0-127>`
  - `program=篳篥` のように和楽器バンクの楽器名（日本語・英語）を書くと自動で Bank 1 が選ばれます（`bank=1 program=9` と同じ）
- 音符: `c..b`（`#`/`+` 嬰記号、`b`/`-` 変記号）、休符 `r`、付点 `.`、長さ `l1..l64`
- オクターブ: `o0..o8`, `>` (+1), `<` (-1)
- ベロシティ `v0..v127`、ゲート比率 `q1..q8`
- 和音: `[c e g]4`、ドラムMIDI番号: `36:8` や `[36,42]8`
- 反復: `( ... )*4`、`#` 以降はコメント

---

## Rust ライブラリとしての利用

```rust
use sound_hall_core::{SoundHallEngine, write_wav_i16};
use std::fs::File;

fn main() -> std::io::Result<()> {
    let mut engine = SoundHallEngine::new(44100.0);
    engine.program_change(0, 0);   // Acoustic Grand Piano
    engine.note_on(0, 60, 100);    // C4
    engine.note_on(0, 64, 96);     // E4
    engine.note_on(0, 67, 96);     // G4

    let mut stereo = vec![0.0_f32; 44100 * 2];
    engine.render_stereo(&mut stereo[..22050 * 2]);
    engine.all_notes_off();
    engine.render_stereo(&mut stereo[22050 * 2..]);

    let mut file = File::create("out.wav")?;
    write_wav_i16(&mut file, 44100, 2, &stereo, true)
}
```

---

## WebAssembly / Web Audio API (`sound-hall-wasm`)

外部の `wasm-bindgen` 等を使わず、純粋な C-ABI（`sh_engine_new`, `sh_note_on`, `sh_render_planar` 等）をエクスポートしています。

```bash
rustup target add wasm32-unknown-unknown
cargo build -p sound-hall-wasm --target wasm32-unknown-unknown --profile wasm-release
```

生成された `target/wasm32-unknown-unknown/wasm-release/sound_hall_wasm.wasm` を、同梱の ESM ラッパー [`crates/sound-hall-wasm/web/sound-hall.js`](crates/sound-hall-wasm/web/sound-hall.js) および [`crates/sound-hall-wasm/web/worklet-processor.js`](crates/sound-hall-wasm/web/worklet-processor.js) からそのまま `AudioWorklet` で鳴らすことができます。

---

## テスト

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace
python3 -B -m unittest discover -s tools/tests -p 'test_*.py'
node --test tools/tests/*.test.mjs
```

---

## ライセンス

Dual-licensed under [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE).


ピアノの減衰・倍音バランスの表（`crates/sound-hall-core/src/piano/params.rs`、`piano/measured.rs`）は、Alexander Holm による Salamander Grand Piano V3 の録音から測った値で、[CC-BY 3.0](https://creativecommons.org/licenses/by/3.0/) に従いここにクレジットする（録音そのものは含まない）。
