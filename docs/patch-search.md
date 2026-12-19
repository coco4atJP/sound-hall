# 参照音から音色を探索する

`tools/patch_search.py` は、短い WAV と同じフレーズの `.shp` を使い、指定したトラックのパッチを調整します。参照音は探索時にだけ読み込みます。出力は単独で再生できる通常のセッションです。Python 3.9 以降の標準ライブラリとビルド済みの CLI を使用します。

## 再現できる実験

FM エレピの立ち上がりを変えた音を目標にして、その音から元の設定を探せるか試します。リポジトリのルートで実行してください。

```bash
cargo build --release
hall=./target/release/sound-hall
"$hall" agent patch 0:5
cat > input.shp <<'EOF'
session 1
tempo 0 120
track lead 0 0:5 reverb=0 chorus=0
patch attack=0.002
note 0 0.9 F#4 100
EOF
sed 's/attack=0.002/attack=0.18/' input.shp |
  "$hall" agent render - -o target.wav --float --sample-rate 16000 --tail 0.25
python3 tools/patch_search.py input.shp target.wav --track lead \
  --keys attack --budget 16 --seed 0 --tail 0.25 -o best.shp
"$hall" agent render best.shp --solo lead --float --sample-rate 16000 --tail 0.25 -o best.wav
```

探索結果は標準出力に JSON で返ります。`baseline_distance` が元の音と参照音の距離、`best_distance` が採用した設定での距離、`parameters` が採用値、`renders` が元の音を含む実際のレンダー回数です。元の音より近づかなければ元の設定を残します。出力先には新しいファイル名を指定してください。

## 自分の音で使う

- 対象の楽器だけが鳴る録音を用意し、音の始まる時刻、音高、長さ、強弱をスコアと揃えます。WAV は PCM16 または IEEE float32、モノラルまたはステレオ、8〜192 kHz、20 ms〜30 秒、最大 48 MiB に対応します。
- `agent patch BANK:PROGRAM` の `parameters` から、調整したいキーを選びます。たとえば `--keys attack release op2.level` を指定できます。波形などを切り替えた後の設定は `agent patch BANK:PROGRAM key=value` で確認します。候補の波形で別の設定が無効になった場合は、その候補を除外して探索を続けます。無効だった候補数は `rejected`、最初の診断は `first_rejection` に記録されます。
- 参照音のサンプルレートで対象トラックをソロにし、先頭から録音の長さまでを比較します。レンダーが短いときは後ろを無音で埋めます。余韻を合わせたい場合は `--tail` を十分長くとります。既定は 1.5 秒です。
- `--budget` がレンダー上限（既定 32）、`--seed` が探索用の乱数シード（既定 0）です。順序を変えた座標探索と複数パラメーターを同時に動かすランダム探索を行います。再現には同じ入力と同じビルド・実行環境を使用します。`--binary` で CLI の場所を変更できます。

## 距離の意味

約 5 ms ごとの音量の推移と、約 45 ms の Hann 窓を半分ずつ重ねた短時間フーリエ変換のスペクトルを比較します。左右のパワーを足し、各特徴量のパワーを 4 乗根で圧縮してから全区間で正規化します。距離は各ベクトルの二乗距離の和を 4 で割った値です。全体のゲインや左右の位相差による影響を抑え、立ち上がりや弱い倍音も比較できます。

0 に近いほど、この測り方では録音に似ています。定位や音量の絶対値、楽曲としての良さは判定しません。タイミングのずれや録音環境にも影響されます。異なる音域やベロシティでも再生し、音色の変化を確かめてください。

```bash
python3 -B tools/tests/test_patch_search.py
```
