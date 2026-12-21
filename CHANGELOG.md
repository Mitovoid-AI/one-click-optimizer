# Changelog

The release workflow copies the section for each version into the GitHub
release notes, and the app shows it under "What's new" in the update prompt.

## v0.6.0
- Disk space: a new page with four tabs. Nothing is removed until you press the button, and each item is checked again right before it goes
- Map: where the space on each drive goes, three folder levels deep, the biggest files, space by file type and how much hasn't changed in a year. Read-only; Show in Explorer opens any row
- Leftovers: AI model downloads (Hugging Face, Whisper, PyTorch), conda environments left behind after conda was uninstalled, extensions of editors you uninstalled, old driver installer folders, a finished Windows reset's leftovers and broken `.git` folders
- Duplicates: files of 1 MB or more with the same content (SHA-256) in your user folder and other drives. One copy always stays; copies in code, data and video-editing project folders are never ticked
- Downloads: old installers (the newest of each app stays), installers already unzipped, files downloaded twice and empty folders
- Removed items go to the Recycle Bin by default. Or choose a quarantine folder on the same drive (undo from History for 30 days) or delete for good. Items too big for a drive's Recycle Bin go to the quarantine folder instead
- Never touched: Windows, Program Files, installed apps' folders, anything a shortcut, a startup entry, a service or PATH points to, key and password files, other users' folders, and any folder you add to `protected_folders` in settings.json
- Seeing everything is free; cleaning Leftovers, Duplicates and Downloads is Pro, like Developer junk
- Developer junk: Python environments without a requirements file are no longer ticked, and their package list is saved to `requirements-frozen.txt` before deleting. Conda environments inside projects (`.conda`), the Gradle wrapper downloads, the npx cache and pnpm stores on other drives are found too
- Command line: `oneclick-cli storage`, `leftovers`, `dupes` and `downloads` (all read-only, `--json` for machine-readable output)

## v0.5.0
- Pro is on sale: $10 lifetime until 31 January 2027, then $20 lifetime. Pay once, no subscription, and use it on up to 3 PCs
- What stays free: scanning, the health score, every detail page, fixes one by one and undo. One-click Optimise is free 3 times; cleaning developer junk, Autopilot and Focus mode are Pro
- Activating Pro shows each step, then a short celebration
- Focus mode and Autopilot can always be switched off, with or without Pro. Without Pro, the tray switches Focus mode off by itself and puts everything back
- The website has terms, privacy, refund and open-source license pages

## v0.4.0
- Developer junk: finds node_modules, build folders, Python environments and package caches, and shows how much space they take. Projects nobody changed for a month are ticked
- Autopilot: a daily or weekly clean-up that runs on its own when your PC is idle. By default it closes only Gradle and Kotlin build daemons; dev servers and adb need a switch. A program must have been idle for 30 minutes with nothing connected to it
- "Never close this" in History: one-click Optimise won't tick that program and Autopilot won't close it
- Focus mode: one switch gives the apps you're using full power, and turning it off puts everything back
- New notifications and a new update window with what's new and a progress bar
- Pro ($10 once, no account): unlimited one-click Optimise, cleaning developer junk, Autopilot and Focus mode. It stays switched off, with everything free, until the store is set up
- Cleaner look: solid buttons, calmer colours, no decorative icons
- Command line: `oneclick-cli dev` lists developer junk, `oneclick-cli bench` measures your PC
- The installer adds the open-source license notices (THIRD-PARTY-NOTICES.txt)

## v0.3.1
- The update prompt shows the real download size (it said "0 MB" for files under 1 MB)
- "What's new" in the update prompt shows these notes as a clean list

## v0.3.0
- Releases on GitHub with the installer, the portable app, the command-line tool and checksums
- Automatic update check when the app opens and every 6 hours from the tray: Update now, Skip this version or Later
- Updates are verified against the release's SHA-256 before they are installed
- Tray menu: Check for updates
- The version number is shown in the sidebar

## v0.2.0
- Per-user installer with Start menu and desktop shortcuts, tray watch at sign-in, and uninstall from Settings > Apps
- Start screen with one Scan button, deep scan with a health score, and one-click Optimise
- Junk file cleaning, health checks and RAM upgrade advice
- Tray quick panel with one-click Optimise
