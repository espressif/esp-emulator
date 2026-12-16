# 74HC595: an example part that chains on SPI

A virtual 74HC595 shift register, written in Rust. The firmware writes to it
over SPI as it would to a real one, and several can share one chip select,
each passing what it shifts out to the next. It is the shift register the
[part-links board](../../boards/part-links/README.md) runs, two in a chain.
To start a part of your own, copy the simpler
[push button](../pushbutton/README.md) and follow its "Make your own part"
steps; this one shows what a chain adds: an SPI claim whose data in, data
out, or both are nets, and an answer to every transfer.

## What it models

TI's SN74HC595 (datasheet SCLS041), written over SPI:

- `SER` is its data in and `SRCLK` its clock: the chip's MOSI and SCLK, or
  for the next one in a chain, a net the one before drives.
- `RCLK` is wired to the chip select. When it rises at the end of a
  transfer, the outputs QA to QH take the shift register. A transfer the
  next one continues (`cs_keep_active`) leaves them alone.
- `QH_OUT` is QH′, its serial out. Each byte clocked in pushes the register
  out on it, most significant bit first unless the transfer says otherwise:
  what goes out is the register as it was, then every byte in but the last.

The part claims the chip select on `RCLK`, with `SER` as its MOSI and
`QH_OUT` as its MISO. On the board, the first one's `QH_OUT` and the second
one's `SER` are on one net only parts are on, from 64 up, and a `net` wire
names both parts. The emulator sends a transfer to the one fed by the
chip's MOSI and asks it what it shifts out; that goes into the next one as
its transfer. So a two-byte write leaves the second byte on the first one's
outputs and the first byte on the second one's.

## What it does not model

- `SRCLR` and `OE`: the register is never cleared, and the outputs are
  always driven.
- The outputs as pins: they are the part's state, not levels other parts
  see.
- The register's value at power-on, which is 0 here.

## Interactions

None: the firmware is its only user. Its state is the outputs, `outputs`,
QH first, as `0x3C`.

## Build it

You need Rust (<https://rustup.rs>) and its WebAssembly target:

```sh
rustup target add wasm32-unknown-unknown
```

Then, in this directory:

```sh
cargo build --release --target wasm32-unknown-unknown
```

The part is `target/wasm32-unknown-unknown/release/hc595.wasm`.
`cargo test` runs the part's own tests on your computer, without the emulator.
