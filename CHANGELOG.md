# Changelog

## 0.1.4 (2026-12-29)
- Linux: the window is drawn without the graphics card. In our test it takes 22 MB of memory instead of 122 MB, opens three times as fast, and needs about a tenth of the processor time while it is open. It uses none of the graphics card's memory and looks the same.

## 0.1.3 (2026-12-25)
- FloppaOS: shows at the top when Game Mode is on, and for which game.
- Performance: the small start partition (/boot/efi) is no longer listed as a disk of its own.

## 0.1.1 (2026-12-24)
- Drag CPU, Memory, Disk, GPU (and the columns on Details) to the place you want them. The order is remembered.
- The sorted column has an arrow and an underline: down = biggest on top, up = smallest on top.
- Startup apps: your apps on top, parts of the system in their own section, folded in.
- Sorting, update speed and column order are remembered (settings.txt in the app's settings folder).

## 0.1.0 (2026-12-23)
First version: processes, performance, startup apps, users, details, services, settings, tray icon,
and "Replace Windows Task Manager".
