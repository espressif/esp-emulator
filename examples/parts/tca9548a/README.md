# TCA9548A: an example part that switches an I2C bus

A virtual TCA9548A eight-channel I2C switch, written in Rust. The firmware
talks to it over I2C as it would to a real one, and the devices behind its
channels answer only while their channel is open. It is the switch the
[part-links board](../../boards/part-links/README.md) runs, with an SHT31
behind each of two channels. To start a part of your own, copy the simpler
[push button](../pushbutton/README.md) and follow its "Make your own part"
steps; this one shows what a switch adds: the `i2c_switch` claim, and
`open_channels` from `poll`.

## What it models

TI's TCA9548A (datasheet SCPS207) at 0x70, or 0x71 to 0x77 as the board's
`addr` straps it:

- The control register: a write sets it to the last byte written, bit N
  opening channel N, and a read returns it. Every channel is closed at
  power-on.
- Eight channels, `SC0`/`SD0` to `SC7`/`SD7`. A channel is two nets only
  parts are on, from 64 up: the board puts a device's `SCL` and `SDA` on the
  same nets, and `net` wires name both parts. A channel the board leaves
  unwired is not claimed.

The part claims its address and the switch: the bus it sits on and each
wired channel. After a write that changes which channels are open, its next
poll says so (`open_channels`): the host polls it right after the write and
sends that before the write's reply. The emulator asks a device behind a
channel only while that channel is open. Two devices at one address behind
two open channels would both answer, as on a real bus: the emulator names
them in a warning, once, and the latest to claim it answers.

## What it does not model

- The RESET pin, and the voltage translation between the bus and the
  channels.
- Bus capacitance and the switch's own delay.

## Interactions

None: the firmware is its only user. Its state is the open channels,
`open`, as `0,1` or `none`.

## Build it

You need Rust (<https://rustup.rs>) and its WebAssembly target:

```sh
rustup target add wasm32-unknown-unknown
```

Then, in this directory:

```sh
cargo build --release --target wasm32-unknown-unknown
```

The part is `target/wasm32-unknown-unknown/release/tca9548a.wasm`.
`cargo test` runs the part's own tests on your computer, without the emulator.
