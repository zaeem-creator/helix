const pill = document.getElementById("status-pill");
const statusText = document.getElementById("status-text");
const portInput = document.getElementById("port");
const tokenInput = document.getElementById("token");
const saveBtn = document.getElementById("save-btn");
const hint = document.getElementById("hint");

function renderStatus(res) {
  if (!res) return;
  pill.classList.toggle("on", !!res.connected);
  statusText.textContent = res.connected ? "Connected" : "Offline";
  portInput.value = res.port || 7700;
  hint.textContent = res.connected
    ? `Live on ws://127.0.0.1:${res.port}/ws/chrome (v${res.version}).`
    : `Waiting for Helix on ws://127.0.0.1:${res.port}/ws/chrome.`;
}

chrome.runtime.sendMessage({ type: "get_status" }, renderStatus);

chrome.storage.local.get(["token"], (s) => {
  if (s && s.token) tokenInput.value = s.token;
});

saveBtn.addEventListener("click", async () => {
  const port = Math.max(1024, Math.min(65535, Number(portInput.value) || 7700));
  const token = tokenInput.value.trim();
  await chrome.storage.local.set({ port, token });
  statusText.textContent = "Connecting";
  chrome.runtime.sendMessage({ type: "reconnect" }, () => {
    setTimeout(() => {
      chrome.runtime.sendMessage({ type: "get_status" }, renderStatus);
    }, 600);
  });
});
