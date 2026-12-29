# Changelog

All notable changes to this project are documented in this file.

## [Unreleased]

## [0.6.0] - 2026-12-30

### Added
- Record performance samples to CSV from the Performance page.

### Fixed
- Linux process disk rates use the time since the last successful I/O counter read.
- Idle processes no longer reset the Last active time in App history.
- CSV exports keep existing files when names collide.

## [0.5.4] - 2026-12-15

### Fixed
- Performance page: clicking the text on a device card now selects the device, and double-click and
  right-click work on the text of the cards and of the mini view.

## [0.5.3] - 2026-12-13

### Changed
- Linux: NVIDIA per-process statistics are only queried when the process list is refreshed.

### Fixed
- In narrow windows the search field no longer overlaps the header buttons. The buttons shrink to
  icons, and if that is not enough the search field moves below the title.

## [0.5.2] - 2026-11-30

### Added
- Linux: games started from Steam appear as their own app with the game's name and icon, instead of
  being counted under Steam.

## [0.5.1] - 2026-11-14

### Fixed
- Linux: after "Download and install" the settings showed "Update failed: No such file or directory",
  although the update was installed. Vigil tried to restart from the replaced program file. It now
  restarts the new version, and if that is not possible, it says that the update is installed and
  Vigil needs a restart.
- Portable copies on Linux could restart the old version after an update.

## [0.5.0] - 2026-11-14

### Added
- Linux: application icons in Processes, Details and Users, from the app's `.desktop` file and the
  desktop's icon theme.
- Performance: summary view (device list only) and mini view (one graph only) in a small window that
  stays on top. Open them from the `…` menu, by double-clicking a device, or with `vigil --summary`
  and `vigil --mini <device>`. Double-click or Esc returns to the full view.

### Changed
- Performance: even spacing between the device list, the details and the window edges.
- Linux: slow sensors (NVMe and Wi-Fi temperatures) are read every few seconds instead of on every
  refresh. A refresh took 50 ms on a test system, 37 ms of it for these sensors.

### Fixed
- KDE Plasma on Wayland: "Always on top" had no effect. Vigil now asks KWin directly.
- `vigil --snapshot` printed GPU load and memory as raw debug values.

### Security
- Linux: updates are downloaded into a new private folder with a random name instead of a fixed path
  in `/tmp`, where another local user could swap the file before installation.
- Updated `tokio` to 1.54.1 (RUSTSEC-2026-0386).

## [0.4.0] - 2026-10-27

### Added
- Updates from the settings: the current version, "Check for updates" and "Download and install". A
  small dot on Settings shows when a new version is out; there are no pop-ups.
- Automatic check at most once a day, switchable in the settings. This is the only network connection.
- `vigil --update` installs the latest release from a terminal.
- Releases carry a minisign signature of `SHA256SUMS.txt`. An update is installed only if the signature
  and the checksum match.

## [0.3.0] - 2026-10-11

### Added
- Windows installer (`VigilSetup-<version>.exe`): per-user installation without administrator rights,
  updates in place, removable through Windows Settings. The portable zip is still available.
- Windows: application icons from the executables; processes are named by their file description.

### Changed
- Quieter interface: system UI font, calmer colors, fewer borders. Removed the resource tiles and filter
  chips on the Processes page, the CPU/memory summary in the navigation and the permanent status bar.
- Processes page: plain group headings, aligned column titles, heat map only for noticeable usage,
  GPU columns hidden without GPU data, compact detail strip (off by default).
- Performance page: borderless device list and figures, temperatures as values instead of extra graphs.

### Performance
- The Processes page no longer redraws at the display refresh rate; idle CPU usage dropped from about
  10 % to below 1 % of one core.
- Windows: one data sample takes about 10 ms instead of 39 ms (native process, disk and network queries,
  per-process caching, no periodic WMI queries).

### Fixed
- Windows: disks showed 0 % active time; active time, response time and capacity are now reported per drive.
- Windows: kernel CPU time, suspended processes, cache sizes and hardware-reserved memory were missing.
- Windows: garbled names for executables with a malformed version resource.

## [0.2.0] - 2026-10-04

### Added
- Temperatures everywhere: CPU (package and per core), memory modules, every disk (NVMe, SATA via `drivetemp`),
  network adapters, GPUs and batteries — shown in the sidebar, the overview tiles, the status bar and as graphs.
- **Sensors** view on the Performance page listing every hardware sensor (temperatures, fans, voltages, currents, power)
  grouped by chip, with warning and critical thresholds.
- **Battery** view: charge and power-draw graphs, energy, health (full vs. design capacity), cycle count, time remaining.
- GPU power draw, fan speed and clock; Wi-Fi signal strength; context switches, interrupts and per-core frequencies.
- Processes page: overview tiles (CPU, memory, disk, network, GPU) that jump to their Performance view,
  filter chips (All / Apps / Background / System) with counts, "Hide idle processes", collapsible groups,
  app icons/avatars, status badges and a detail pane for the selected process with live CPU, memory and disk graphs.
- Details page: optional process tree view.
- Properties window with tabs for General, Threads, Open files and Environment (with filter).
- Export the process list as CSV (saved to the Downloads folder).
- Hover any graph to see the exact value and how long ago it was measured.
- `VIGIL_SYS_ROOT` environment variable to point the sensor and battery readers at another sysfs tree (testing).

### Changed
- Redesigned interface: icon navigation rail with live CPU/memory summary, cleaner header with a single View menu,
  card-based Performance and Settings pages, refined light and dark palettes, status bar with icons.

### Performance
- The full process scan only runs at the update speed while the Processes, Details or Users page is visible;
  otherwise every fifth refresh (GPU usage keeps updating). Idle processes skip most per-process reads,
  GPU file-descriptor rescans are tiered, and per-page aggregates are cached per scan.
  In our measurements the sampling thread uses about 30 % less CPU with many processes.

## [0.1.0] - 2026-10-01

### Added
- Processes page with app grouping, heat-map columns, search and column chooser.
- Performance page: CPU (overall/per core), memory, disks, network adapters and GPUs (AMD, Intel, NVIDIA).
- App history, Startup apps, Users, Details and Services pages.
- Process actions: end task, end process tree, kill, suspend/resume, efficiency mode, priority, affinity,
  open file location, search online, copy, properties, run new task, retry as administrator.
- Linux backend reading `/proc` and `/sys` directly; Windows backend using sysinfo and Win32.
- Light/dark/system theme, zoom, update speed, persistent settings, keyboard shortcuts.
- Packaging: .deb, .rpm, tarball with installer, Arch PKGBUILD, Windows zip; CI for Linux distributions and Windows.
