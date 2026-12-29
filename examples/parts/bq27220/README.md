# BQ27220: an example part somebody sets

A virtual BQ27220 battery fuel gauge on I2C, written in Rust. The firmware
reads it as a `bq27220` driver does, and a page or a script sets the battery.
It is the fuel gauge of the [ESP-Mosaico board](../../boards/mosaico/README.md).

## What it models

The gauge answers at 0x55, or at the address the board gives it. A write's
first byte is a command, and a read returns the 16-bit value at that command,
low byte first:

| Command | What it reads |
|---|---|
| `06h` | Temperature, in 0.1 K |
| `08h` | Voltage, in mV |
| `0Ah` | Battery status: discharging, battery present (`BATTPRES`), full |
| `0Ch` | Current, in mA, below zero while discharging |
| `10h`, `12h` | Remaining and full-charge capacity, in mAh |
| `2Ch`, `2Eh` | State of charge and state of health, in percent |
| `3Ah` | Operation status: the security mode (sealed at start), initialised, CONFIG UPDATE |
| `3Ch` | Design capacity, 2000 mAh |

`Control()` at `00h` takes a subcommand, echoed at `3Eh` with its answer at
`40h`. The device number (`0001h`) answers `0220h`, the firmware version
(`0002h`) `0190h` and the hardware version (`0003h`) `00A8h`. The two unseal
keys `0414h` `3672h`, the full-access key `FFFFh` twice, `0030h` to seal and
`0090h`, `0091h`, `0092h` to enter and leave CONFIG UPDATE act as on the
gauge.

## Use it

| Input | What happens |
|---|---|
| `set:charge=<percent>` | the state of charge, 0 to 100 |
| `set:voltage=<mV>` | the battery voltage |
| `set:current=<mA>` | the current, below zero while discharging |
| `set:temperature=<°C>` | the temperature |
| `set:present=<0\|1>` | battery presence (`BATTPRES` in `BatteryStatus`) |

From the command line, with `--control-tcp`: `part gauge input set:charge=15`.
`state` shows the five values. The battery starts present at 80 %, 3900 mV, at rest,
25 °C.

## What it does not model

- The battery itself: the charge does not fall as current flows.
- Battery-detection state machines (`BIEnable`, `BAT_INSERT()`, `BAT_REMOVE()`). `set:present=0` only clears `BatteryStatus.BATTPRES`; voltage, charge, current and the other status flags remain controlled independently by their own inputs.
- Other `Control()` subcommands, which answer zero, and calibration.
- What the data memory means. A driver can unseal the gauge with the keys
  it ships with, enter CONFIG UPDATE and write its battery profile, and it
  reads the same bytes back, but they change nothing the gauge reports. The
  memory starts as zeros and is not kept over a restart of the emulator.
- The alert pin.

## Wire it

```json
"gauge": { "module": "bq27220.wasm", "pins": { "SCL": 3, "SDA": 56 } }
```

## Build it

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
```

The part is `target/wasm32-unknown-unknown/release/bq27220.wasm`. `cargo test`
runs its tests without the emulator.
