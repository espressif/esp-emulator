# ES8311: an example part that plays and hears

A virtual Everest ES8311 mono audio codec, written in Rust: a speaker output
and a microphone input on one I2S port, set up over I2C. It is the codec of
the [ESP-Mosaico board](../../boards/mosaico/README.md).

## What it models

- **Registers** on I2C at 0x18, or at the address the board gives it (0x19
  on an ESP-Mosaico). A write is a register address and then bytes; a read
  returns the bytes from that address on. All 256 registers read back what
  was written, and the three identity registers (`FDh`, `FEh`, `FFh`) read
  `83h`, `11h`, `00h`, which is how `esp_codec_dev` recognises the chip.
- **Playing.** What the chip sends on I2S goes out through the DAC: the left
  slot, at the DAC volume (`32h`, 0.5 dB a step, `BFh` is 0 dB), silent
  while the DAC is muted (`31h`) or the amplifier's enable pin is low.
- **Hearing.** What the microphone hears goes back to the chip in every
  slot of the frame, at the rate and width the firmware set.

## Use it

A host plays what the part makes and supplies what it hears, as mono 16-bit
samples. From the command line:

```sh
esp-emu ... --cosim-board board.json \
    --part-wav codec=played.wav --part-wav-in codec=said.wav
```

In a page, the worker's `audio_out` and `audio_in` messages do the same.

| Input | What happens |
|---|---|
| `set:tone-hz=<Hz>` | the microphone hears a tone at -12 dBFS in place of what the host supplies, at most half the record rate; 0 turns it off |

`state` shows `playing`, `level-dbfs` (the peak of the last 100 ms played),
`volume-db`, `muted`, `amplifier`, the rates `play-hz` and `record-hz`, and
`tone-hz`.

## What it does not model

- The clock registers: the rate is the one the I2S port runs at.
- The microphone gain, the ADC volume, the equaliser and the DRC.
- The analog side: no noise, no distortion, no pop when it powers up.

## Wire it

```json
"codec": { "module": "es8311.wasm", "addr": 25,
           "pins": { "SCL": 3, "SDA": 56, "DSDIN": 52, "ASDOUT": 40, "PA": 45 } }
```

`DSDIN` is the pad the chip transmits on and `ASDOUT` the pad it receives
on. Leave `PA` out when the amplifier is always on.

## Build it

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
```

The part is `target/wasm32-unknown-unknown/release/es8311.wasm`. `cargo test`
runs its tests without the emulator.
