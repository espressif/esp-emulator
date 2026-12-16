# ADS1115: an example part that reads other parts

A virtual ADS1115 16-bit ADC, written in Rust. The firmware talks to it over
I2C as it would to a real one; its four inputs read what other parts drive on
them. It is the ADC the [part-links board](../../boards/part-links/README.md)
runs. To start a part of your own, copy the simpler
[push button](../pushbutton/README.md) and follow its "Make your own part"
steps; this one shows what a part that reads another part adds:
`ON_MESSAGE`, `on_analog` and `on_level`.

## What it models

TI's ADS1115 (datasheet SBAS444) at 0x48, or 0x49 to 0x4B as the board's
`addr` straps it:

- The address pointer, and the conversion, config and threshold registers.
  A read clocks out the register the pointer names.
- The config register's multiplexer (each input against ground, or the four
  differential pairs), its gain (±6.144 V to ±0.256 V full scale) and its
  mode: one-shot, where writing OS starts a conversion, or continuous, where
  the conversion register follows the inputs.
- A conversion is two's complement, clipped at full scale.

Its inputs claim nothing. The board puts an input on the same net as the
part that drives it, and a `net` wire names both: the emulator hands this
part what the other drives (`on_analog`), and it reads a voltage as itself
and a level (`on_level`) as 0 V or the 3.3 V rail.

## What it does not model

- Conversion time: a conversion is ready at once, so OS always reads 1.
- The comparator and the ALERT/RDY pin.
- Input impedance, noise and the data rate's filtering.

## Interactions

| Name | What it does |
|---|---|
| `set:a0=<mV>` to `set:a3=<mV>` | Put a voltage on an input by hand, for one no part drives. |

Its state is the voltage on each input, `a0` to `a3`, and the last
`conversion`.

## Build it

You need Rust (<https://rustup.rs>) and its WebAssembly target:

```sh
rustup target add wasm32-unknown-unknown
```

Then, in this directory:

```sh
cargo build --release --target wasm32-unknown-unknown
```

The part is `target/wasm32-unknown-unknown/release/ads1115.wasm`.
`cargo test` runs the part's own tests on your computer, without the emulator.

## Put it on a board

A board file for `esp-emu --cosim-board`, with the bus on GPIO 6 and 5 and a
knob on input `A0`, the two on one net with the chip's ADC pad, GPIO 1:

```json
{
  "parts": {
    "knob": { "module": "potentiometer.wasm", "pins": { "W": 1 } },
    "adc": { "module": "ads1115.wasm", "pins": { "SCL": 6, "SDA": 5, "A0": 1 } }
  },
  "wires": [ { "type": "net", "net": 1, "parts": ["knob", "adc"] } ]
}
```

With no chip pad on the net, number it from 64 up: `"W": 64`, `"A0": 64`
and `"net": 64`.

## What is in it

| File | What it does |
|---|---|
| `Cargo.toml` | A `cdylib` crate: it builds to a `.wasm` module. It depends on [`esp-part`](../../../esp-part/README.md), the part SDK. |
| `src/lib.rs` | The ADC (`Ads1115`), as an `esp_part::Device` that answers I2C and hears its inputs, and the `export_part!` line that makes it a part. |
