# Fixtures

Payloads from the examples of Shelly's Gen2+ API documentation
(<https://shelly-api-docs.shelly.cloud/gen2/>), with the device ids, MAC
addresses, Bluetooth addresses (`00:00:5e:00:53:xx`, the range RFC 7042
sets aside for documentation) and IP addresses replaced by placeholders. Everything else is as
documented, including what looks odd (an error list on a meter, a negative
phase power).

| File | Documentation page, example |
|---|---|
| `device-info.json` | Shelly, "Shelly.GetDeviceInfo example" (a Pro 4PM) |
| `pro4pm-status.json` | Shelly, "Shelly.GetStatus example" (a Pro 4PM) |
| `switch-status.json` | Switch, "Switch.GetStatus example" |
| `light-status.json` | Light, "Light.GetStatus example" |
| `cover-status.json` | Cover, "Cover.GetStatus example" |
| `em-status.json` | EM, "EM.GetStatus example" |
| `emdata-status.json` | EMData, "EMData.GetStatus example" |
| `em1-status.json` | EM1, "EM1.GetStatus example" |
| `em1data-status.json` | EM1Data, "EM1Data.GetStatus example" |
| `pm1-status.json` | PM1, "PM1.GetStatus example" |
| `notify-status.json` | Notifications, "NotifyStatus", example 1 |
| `getcomponents-bthome.json` | Shelly, "Shelly.GetComponents example" (a BLU sensor's battery among other components) |
| `bthomedevice-config.json` | Dynamic Components → BTHome → BTHomeDevice, "BTHomeDevice.GetConfig example" |
| `bthomedevice-status.json` | Dynamic Components → BTHome → BTHomeDevice, "BTHomeDevice.GetStatus example" |
| `bthomesensor-config.json` | Dynamic Components → BTHome → BTHomeSensor, "BTHomeSensor.GetConfig example" (a door, object 45) |
| `bthomesensor-status.json` | Dynamic Components → BTHome → BTHomeSensor, "BTHomeSensor.GetStatus example" |
| `bthome-device-discovered.json` | Dynamic Components → BTHome, "`device_discovered` example" |
| `bthome-discovery-done.json` | Dynamic Components → BTHome, "`discovery_done` example" |
