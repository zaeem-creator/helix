# Helix Browser Bridge (Chrome Extension)

Permanent Manifest V3 Chrome extension that connects your main Chrome browser directly to Helix over `ws://127.0.0.1:7700/ws/chrome` with zero repeated "Allow remote debugging?" prompts.

## One-time install (30 seconds)

1. Open `chrome://extensions` in Google Chrome.
2. Turn on **Developer mode** (top right).
3. Click **Load unpacked** and select this folder (`extensions/helix-chrome`).

The extension toolbar icon will turn green (`ON`) once Helix is running. No `chrome://inspect/#remote-debugging` toggling is needed.
