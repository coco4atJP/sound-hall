# SoundHall で音楽を作る

Agent はテキストで演奏を記述し、SoundHall は同じ演奏を何度でも合成します。音程・リズム・音色の選択は作り手に任せます。参考録音がある場合は[短い WAV を使ったパッチ探索](patch-search.md)で音色を絞り込めます。再生時に録音やネットワークは不要です。

## 最初のテイク

```bash
cargo build --release --workspace
hall=./target/release/sound-hall
"$hall" agent list
"$hall" agent patch 0:5
"$hall" agent check examples/harbor_lights.shp
"$hall" agent render examples/harbor_lights.shp --solo flugel --from 4 --until 10 -o horn.wav
"$hall" agent render examples/phase_garden.shp --target-lufs -16 --peak-db -1.2 -o garden.wav
```

[Harbor Lights](../examples/harbor_lights.shp) はひとつの旋律をマリンバ、フリューゲルホルン、FM の間で渡す例です。[Phase Garden](../examples/phase_garden.shp) では同じクリップを半拍遅らせて重ね、持続中の倍音を変えます。

次のテキストを `take.shp` として保存するか、`sound-hall agent render - -o take.wav` の標準入力に渡すと、マリンバに FM の応答が重なります。Web Studio のエディターにも直接貼れます。

```text
session 1
tempo 0 96
tempo 8 110 ramp
end 9

clip call 4
note 0 0.38 F#4 88
note 0.5 0.38 A4 78
note 1 0.92 E5 96
note 2.5 0.38 D5 73
note 3 0.85 C#5 84

track wood 0 0:12 volume=94 pan=42 reverb=45
patch mallet_hardness=0.58
play call 0 repeat=2

track glass 1 0:5 volume=85 pan=88 reverb=58
patch op2.ratio=3.005 op2.level=0.71 release=0.45
curve timbre 0=32 4=77 8=48
curve expression 0=76 4=116 8=94
play call 0.5 transpose=-12 velocity=0.91
note 4.5 3.5 D3,A3,C#4,E4 76
```

## セッション記法

1 行に 1 命令。空白区切りで、行頭または空白の直後の `#` から行末までがコメントです。先頭の `session 1` に続けて、テンポ、クリップ、トラックの順で記述します。各ブロックは次の宣言で終了します。時間は 0 始まりの **四分音符単位**で、小数も使えます。拍子や音階の制約はありません。

| 記法 | 意味 |
| --- | --- |
| `tempo 0 96` | 全トラック共通。省略時は 120 BPM。最初は 0 拍、以降は昇順。指定範囲は 1〜1000 BPM |
| `tempo 8 110 ramp` | 直前のテンポ点から 8 拍目まで、拍に対して BPM を線形に変化。末尾の ramp を省くとその位置で即時変更 |
| `end 16` | 曲の最短長。余白も保持し、後ろの音は切りません |
| `clip call 4` | 長さ 4 拍の再利用可能な音符列。音の開始はクリップ内、余韻は次のクリップに持ち越せます |
| `note 1.5 0.75 F#4,A4,64 92` | 開始、長さ、音高、ベロシティ 1〜127。単音も和音も可。MIDI 60 は C4。クリップ内では相対位置、トラック内では曲頭からの位置 |
| `track solo 2 3:11 volume=99 pan=69` | ID、チャンネル、バンク番号と音色番号。ID とチャンネルはそれぞれ重複不可。メロディーは 0〜15 のうち 9 以外 |
| `track kit 9 drums` | ドラム専用。音高は 35〜81。各打音の減衰はキットが管理 |
| `play call 4 repeat=2 transpose=7 stretch=0.5 velocity=0.8` | 4 拍目に配置。繰り返し回数、半音単位の移調、時間倍率、強さ倍率の既定は順に 1、0、1、1。変換後の範囲外の音はエラー |
| `patch attack=0.018 op2.level=0.5` | トラック全体の音色を編集。秒、Hz、セントなどの単位と選択肢は下記参照。1 キーにつき 1 回 |
| `curve bend 0=-60 0.15=0 3=0 3.5=-32` | 拍に対して線形に補間。発音中の音にも反映。実時間で最大約 4 ms 間隔で計算し、MIDI 値が変わる点だけ送信 |
| `step sustain 0=127 3.94=0` | 指定拍で即時に制御値を変更。ペダルは 64 以上で踏み込み、最後に必ず解放 |

各制御はトラックごとに `curve` または `step` の 1 行にまとめます。最初の点までは初期値、最後の点以降は最終値です。同じチャンネル・同じ音高の重なりは、前のノートオフが新しい音を消すため拒否します。終端と次の開始が同時なら再打鍵できます。異なる音のレイヤー、ユニゾン、個別のピッチベンドには別チャンネルを使います。

### 音色と時間変化

- `agent list` は全バンクの 203 音色と 47 打音を返します。`pitch_range` は目安です。`agent patch 0:81 osc1_wave=4` で変更後の値と範囲を照会できます。`parameters` の各項目は `value, min, max, discrete, choices` を持ちます。列挙型は choices の 0 始まりの添字を渡します。
- `attack, decay, release` は秒、`sustain` は 0〜1 のレベル、`gain` は線形倍率。FM のオペレーターは 1〜4。例えば `op2.ratio` は基音との比、`op2.fixed_hz` は正のとき比率・デチューンを上書きします。パルス幅は `osc1_wave=4`、カスタムフォルマントは `formant=7` を選んでから設定します。
- 初期値と時間変化の両方に使えるのは `volume, expression, pan, depth, reverb, chorus` の 0〜127。CC7 と CC11 は二乗カーブです。リバーブとコーラスは明示値を優先し、0 でセンドを止めます。ドラムは chorus 非対応です。
- メロディーの `bend` はセント。既定 ±200、トラック宣言の `bend_range=12` で ±1200。指定範囲は 1〜24 半音です。`modulation` は CC1 で、ビブラートなどの効果は楽器に依存します。`sustain` は CC64、step 専用です。
- `timbre` は CC74 で、0・64・127 が順に 1/16・1・16 倍に対応します。減算合成はカットオフ、FM はオペレーター間の変調の深さを滑らかに動かします。弓弦と管楽器ではこの値の平方根（1/4〜4 倍）で、弓が作る倍音や息のスペクトルを整えるフィルターを動かします。FM の Parallel とその他の音源には使えません。フィードバックは別に調整します。

## 管弦楽を立体的に録る

[星の潮](../web/scores/tide_of_stars.shp) はニ長調、3 拍子、44 小節の 13 パートです。ピアノの A–D–E–F♯ がクラリネットと第 1 バイオリンに移ります。第 29 小節で低弦とティンパニが加わった全奏を聴いた後、第 37 小節の変ロ長調と、その先でニ長調に戻る瞬間を比較できます。

```bash
hall=./target/release/sound-hall
score=web/scores/tide_of_stars.shp
"$hall" agent render "$score" --room-size 0.96 --damp 0.28 --master transparent --target-lufs -17 --peak-db -2 -o tide.wav
"$hall" agent render "$score" --solo firsts --from 58 --until 83 --reverb 0 --float -o violins.wav
```

- `pan` は左右の配置、`depth`（CC16）は舞台上の前後です。0 が最前列で初期値。127 では直接音の低域の振幅が半分になり、さらに 2.4 kHz 付近から高域が丸くなります。残響への送りは保たれるので、奥の奏者ほど反射音の割合が増えます。複数のピアノは共通の響板を駆動するため、響板成分の奥行きは各入力の大きさで加重平均します。
- `track horn 8 0:60 pan=45 depth=35 reverb=64` のように、奥行きと残響への送りを別々に指定できます。`curve depth 0=48 16=8` は 16 拍かけて手前に移す例です。移動は聴感上の調整で、音の到着時刻と音高は変えません。
- `--room-size` は 0.1〜0.96、`--damp` は 0〜0.95。大きいほどそれぞれ部屋が広がり、高域の吸音が強くなります。全体の残響量は `--reverb`（初期値 0.48）で調整します。Web 版の室内楽ホール、コンサートホール、大ホールは順に (0.25, 0.54)、(0.78, 0.38)、(0.96, 0.28) です。部屋の指定はレンダーごとに行い、結果の `hall` に記録されます。
- 音割れを切り分けるには、同じ区間で `--solo` と `--reverb 0 --chorus 0` を試します。`max_step` は出力波形で隣り合うサンプル間の最大振幅差、`max_step_frame` は変化後のフレームの曲頭からの位置（0 始まり）です。サンプルレートで割ると秒になります。無変化なら位置は null です。正常な打楽器のアタックでも大きくなるため、強制的な修正はしません。

## Agent からの呼び出し

成功時は標準出力へ JSON を 1 件、失敗時は標準エラーへ `{"error":"...","line":6}` を返して終了コード 2 になります。該当行がない場合は null です。入力は .shp、従来の .shs、標準 MIDI、または標準入力を示す `-`。旧形式の解釈は既存のパーサーに従います。

- `agent check` は合成前に検証し、長さ、イベント数、トラック数とセッションの各トラック情報を返します。`--events` で編集済みパラメーターと `[秒, 種類, チャンネル, ...]` の配列を追加します。on は音高と強さ、off は音高、cc は番号と値、program は音色番号、bend は 14 ビット値です。
- `agent render` は `-o` なしなら測定だけ行います。既定は 48 kHz、ステレオ PCM16、最大 96 ボイス、余韻 4 秒。`--float` で IEEE float32 WAV、`--sample-rate` は 8000〜192000、`--voices` は 4〜256、`--tail` は 0.1〜60 秒です。
- `--solo ID` は .shp のトラックを単独再合成し、タイムラインを保持します。共有の響板やマスター処理、発音順に依存する揺らぎがあるため、個別出力の合計と全体の音は異なることがあります。
- `--from` と `--until` は秒。開始点を含み終了点を含みません。曲頭から計算するため直前のペダルや残響が残ります。区間をそのまま比較する場合はゲイン調整を省きます。リミッター履歴には開始点より前の処理も含みます。
- `--master transparent|gentle|limiter` でマスターを選択。既定は limiter。`--reverb` と `--chorus` は全体のウェット量 0〜1。`--target-lufs` は区間の統合ラウドネスに合わせる一定ゲインで、`--peak-db` の推定ピーク上限を優先します。音量指定時の既定上限は −1 dBTP。上限だけの指定では減衰のみ行います。
- `audio` の `integrated_lufs` は K 特性とゲートを使った推定値、`true_peak_dbtp` は 4 倍補間の推定値です。無音時や 400 ms 未満で測れないラウドネスは null。音量合わせの後は実際の測定値と `peak_capped` を確認します。短い余韻で末尾が切れていないかは最後の 50 ms の `tail_rms_dbfs` と最終フレームの `end_dbfs` が目安になります。
- `band_energy` は 60、250、1000、4000、10000 Hz で分けた 6 帯域のパワー比です。`correlation` は左右の相関、`mono_loss_db` はモノ化時の損失です。音楽性の評価に使う重みは定めていません。

同一環境での比較はスコア・ビルド・オプションを固定して行います。セッションは 4 MiB、音符は定義と展開を合わせて 128,000 個、制御点は補間前後の計算で最大 200 万。Agent レンダーは余韻込みで最長 30 分、曲頭からのステレオバッファは 1 GiB までです。

## ライブ制御と Web Studio

Web Studio では「星の潮（管弦楽譜）」で譜面を開き、会場を選んで「試聴用に合成」を押すと、別スレッドで合成した音源がプレーヤーに届きます。合成後に譜面を変えてもプレーヤーには直前のテイクが残ります。会場変更は停止して余韻が消えた時点で行えます。Web の試聴用音源と通常の WAV 書き出しは −16 LUFS を目標にし、推定 −1.5 dBTP の上限を優先します。ライブ再生はこの音量調整を通りません。

「水紋」は短い編集用セッションです。ブラウザーからは `SoundHallWasm` の `patchInfo` と `setPatch` で調整できます。

```js
const controls = synth.patchInfo(0, 5).parameters;
synth.setPatch(0, 0, 5, { "op2.ratio": 3.01, release: 0.62 });
synth.noteOn(0, 66, 94);
synth.controlChange(0, 74, 82);
synth.noteOff(0, 66);
```

パッチ変更は次の発音から適用され、プログラム変更とリセットで解除されます。ライブ操作を保存するには .shp に書き込みます。書き出しはスコアとグローバルミックスを使用し、上限は余韻 4 秒込みで 300 秒です。Web のシークはコントローラー状態を復元します。直前の発音と残響を含めて確認するには CLI の区間レンダーを使います。

Rust では `session::parse_session` → `Session::into_playback` の順で曲とチャンネル別のパッチを取り出し、各パッチを `SoundHallEngine::set_patch` で適用してから `MidiSequencer::render_to_buffer` へ曲を渡します。音声を測る関数は `analysis::analyze` です。
