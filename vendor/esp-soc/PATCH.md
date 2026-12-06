# esp-soc patch

This is `esp-soc` from `https://github.com/mikroverk/esp32sim` at `d043ff1`,
copied so Litz can close the gaps the upstream revision leaves in the native
ESP32 BLE controller:

- A scan-list device can carry a GATT table (`Nearby::gatt`). A guest that acts
  as a central and connects to that address discovers the table, reads it and
  writes it, instead of always seeing the controller's one built-in battery
  service. Services and characteristics take a 16-bit UUID or a 128-bit
  `uuid128`, and discovery answers the matching Read By Group Type and Read By
  Type requests, split across the 23-byte default ATT MTU.
- `LE_CREATE_CONNECTION` accepts any scanned address, not only the built-in
  peer's `PEER` address.
- LE Extended Advertising and Scanning, advertising set 0: the parameters,
  data, scan response and enable commands are answered, data may exceed the
  legacy 31 bytes, and a scan enabled through `LE_SET_EXTENDED_SCAN_ENABLE`
  receives LE Extended Advertising Reports (subevent 0x0d) instead of the
  legacy report.
- LE legacy pairing, Just Works: the peer answers a Pairing Request and the
  confirm/random exchange, and the controller reports Encryption Change for
  `LE_START_ENCRYPTION` and `LE_LTK_REPLY` and a failed encryption for
  `LE_LTK_NEG_REPLY`. LE Secure Connections, OOB data and key distribution are
  not modelled.

The rest of the crates are vendored under `vendor/` alongside this one, so a
change to `esp-periph` or a chip crate is one commit.
