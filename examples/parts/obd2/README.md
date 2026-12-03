# OBD-II: an example CAN part

A virtual engine controller on a car's diagnostic CAN bus, written in Rust.
The firmware is the scan tool: it asks for the engine speed with the stock
`esp_twai` driver, as it would through an OBD-II connector and a transceiver.
To start a part of your own, copy the simpler
[push button](../pushbutton/README.md) and follow its "Make your own part"
steps; this one shows what a CAN part adds: a bus claim (`can_bus`),
`ON_MESSAGE`, `on_can_bus`, `on_can_frame` and `can_send`.

## What it models

The controller is one node of an ISO 15765-4 bus with 11-bit identifiers. A
scan tool sends a request to `0x7DF`, which every controller hears, or to
`0x7E0`, the engine controller's own; the answer comes from `0x7E8`. Service
01, "show current data", takes one parameter identifier (PID):

| | Identifier | Data |
|---|---|---|
| The request | `7DF` or `7E0` | `02 01 PID` |
| The answer | `7E8` | `LEN 41 PID DATA...`, padded to eight bytes |

| PID | Value | Data |
|---|---|---|
| `00` | the PIDs it has, from `01` to `20` | four bytes, a bit each |
| `05` | coolant temperature | one byte, degrees Celsius plus 40 |
| `0C` | engine speed | two bytes, quarter revolutions per minute |
| `0D` | vehicle speed | one byte, km/h |

The answer starts 2 ms after the request ended. A PID the controller has not,
another service, an extended or a remote frame gets no answer, as on a car.

The part claims the CAN bus on its transceiver's `TXD` and `RXD` pins, the
pads the firmware gives its TWAI controller. It stands for the rest of the
bus, so it acknowledges the firmware's frames whatever their identifier, and
the firmware needs no self-test mode. Which controller that is, the emulator
works out from the firmware's pin setup. The bit rate is the firmware's: the
part is told it and is not asked.

`set:rpm=3000`, `set:speed=88` and `set:coolant=75` change the readings, from
the control channel (`part NAME input set:rpm=3000`) or a page.

## What it does not model

- Multi-frame messages (ISO-TP flow control), so no VIN and no trouble codes.
- The other services, and negative responses.
- 29-bit identifiers and the other OBD-II bit rates as protocols of their
  own: the part answers at whatever rate the firmware runs.
- A second controller on the bus.

## Build and test

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
cargo test
```

The module is `target/wasm32-unknown-unknown/release/obd2.wasm`. A board file
puts it on the chip's TWAI pads:

```json
{ "parts": { "ecu": { "module": "obd2.wasm", "pins": { "TXD": 4, "RXD": 5 } } } }
```
