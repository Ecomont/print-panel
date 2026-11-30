# Print Panel

**Monitor your 3D printers from the Linux top bar.** See live progress and time remaining, spot a print that needs attention, and open its camera when you want a closer look. Print Panel is a Rust app for GNOME, Ubuntu and other desktops with an AppIndicator tray. It supports Bambu Lab LAN, Klipper/Moonraker, OctoPrint and PrusaLink.

[Download for Ubuntu](https://github.com/Ecomont/print-panel/releases/latest) · [Español](docs/README.es.md) · [Model gallery](docs/models.md) · [Contribute](CONTRIBUTING.md)

[![MIT license](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![CI and release](https://github.com/Ecomont/print-panel/actions/workflows/ci.yml/badge.svg)](https://github.com/Ecomont/print-panel/actions/workflows/ci.yml)

![Print Panel top-bar examples showing 68% progress, completion and an A1 out of filament](docs/images/top-bar.png)

The indicator can follow several printers at once. Open it to see the job, layer count and temperatures reported by each printer. The panel gives live progress priority when a new job starts. Pending alerts remain available in the menu until you mark them as seen.

Use **Aspecto de la barra…** to preview and change the tray appearance. Choose a ring, text or a hidden percentage, and toggle the model drawing, printer name, remaining time and status text.

Open **Vista de impresoras…** to see which printers need attention and view recent print and connection activity. If a Bambu moves to a new IP, Print Panel looks for its LAN announcement and verifies the same serial number in the printer certificate before reconnecting. The menu distinguishes loss of status data from a print problem and reports when the Bambu camera service still responds.

When a print waits for attention, the bar shows the reported reason or error code and the time since Print Panel first saw it stop. The printer view puts the longest waits first.

![Print Panel overview with three demo printers, showing a filament issue and two prints in progress](docs/images/printer-overview.png)

## Get started

1. Download the `.deb` from [GitHub Releases](https://github.com/Ecomont/print-panel/releases/latest). On Ubuntu 26.04 x86-64, open a terminal in the download folder and run the command below. You can also [build the package locally](CONTRIBUTING.md#run-locally).

   ```sh
   sudo apt install ./print-panel_0.3.2_amd64.deb
   ```

2. Open **Print Panel** from the application launcher. The package also starts it when you sign in. Your desktop needs an AppIndicator or a StatusNotifierItem tray. The interface is currently in Spanish.
3. Select **Añadir impresora…** in the indicator. Pick a connector and model, enter the printer's local address and access details, then select **Probar conexión** and **Guardar**. For a Bambu LAN printer already configured in OrcaSlicer, **Importar desde OrcaSlicer…** can reuse its saved profile.

To try the interface with sample data, run `print-panel --demo`. The demo has a separate indicator with selectable print states.

<img src="docs/images/appearance.png" alt="Appearance dialog showing the model silhouette beside a separate 15 percent ring" width="380"> <img src="docs/images/printer-setup.png" alt="Printer settings for a fictional Bambu A1 with an isometric model preview" width="420">

All screenshots use demo data. The top-bar strip uses icons and labels rendered by the app.

## Printers and cameras

| Connector | What you can use | Verified with |
| --- | --- | --- |
| Bambu Lab LAN | Bambu LAN address, serial number and LAN access code | Physical Bambu Lab A1 |
| Klipper + Moonraker | Moonraker URL and API key when required | Simulated service |
| OctoPrint | OctoPrint URL and API key when required | Simulated service and print events |
| PrusaLink | PrusaLink URL with API key or Digest authentication | Simulated service |

Open **Ver cámara…** for the built-in LAN camera on a supported Bambu A1, A1 mini, P1P or P1S. For another printer, you can enter a LAN URL serving JPEG or MJPEG. The camera connects while its window is open. The built-in camera was verified on a physical A1.

The catalogue has **39 selectable model profiles** from Bambu Lab, Prusa, Creality, Elegoo, QIDI, Sovol, Voron, Rat Rig and generic profiles. The connector determines compatibility. The model determines the artwork, and printers with similar chassis can share a drawing. [See the catalogue and export the SVGs](docs/models.md).

[![Selection of original isometric printer icons from the Print Panel catalogue](docs/images/model-preview.png)](docs/models.md)

## Local connections and storage

Print Panel reads status and camera data over your local network. Bambu status uses MQTT over TLS with certificate and printer identity verification. Manual and imported credentials use the desktop keyring. Configuration and pending alerts stay on the computer. [Bambu CA bundle source](https://github.com/Doridian/OpenBambuAPI/blob/main/examples/ca_cert.pem)

## Contribute

You can contribute an isometric drawing, a model profile, connector support or a bug fix. The [contribution guide](CONTRIBUTING.md) explains which files to change, how to test a contribution and what to include in a pull request. GitHub Actions tests pull requests, builds the Debian package and publishes releases from version tags after the checks pass.

Print Panel and its original artwork are released under the [MIT License](LICENSE).
