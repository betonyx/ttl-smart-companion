const portInput = document.getElementById("portInput");
const tokenInput = document.getElementById("tokenInput");
const blockMediaToggle = document.getElementById("blockMediaToggle");
const saveBtn = document.getElementById("saveBtn");
const statusBadge = document.getElementById("statusBadge");
const statusHint = document.getElementById("statusHint");

function renderStatus(status) {
  if (status && status.connected && status.ready) {
    statusBadge.textContent = "Connected";
    statusBadge.className = "badge ok";
    statusHint.textContent = "Live chat composer ready.";
  } else if (status && status.connected) {
    statusBadge.textContent = "Connected";
    statusBadge.className = "badge ok";
    statusHint.textContent = "Waiting for TikTok Live chat input...";
  } else {
    statusBadge.textContent = "Disconnected";
    statusBadge.className = "badge off";
    statusHint.textContent =
      (status && status.error) || "Open a TikTok Live tab to connect.";
  }
}

chrome.storage.local.get(
  { port: 17846, token: "", blockMedia: true },
  (stored) => {
    portInput.value = String(stored.port || 17846);
    tokenInput.value = String(stored.token || "");
    blockMediaToggle.checked = stored.blockMedia !== false;
  }
);

chrome.runtime.sendMessage({ type: "ttl_get_status" }, (resp) => {
  if (!chrome.runtime.lastError) {
    renderStatus(resp);
  }
});

saveBtn.addEventListener("click", () => {
  const port = Math.min(65535, Math.max(1024, Number(portInput.value) || 17846));
  const token = tokenInput.value.trim();
  const blockMedia = blockMediaToggle.checked;
  chrome.storage.local.set({ port, token, blockMedia }, () => {
    statusHint.textContent = "Saved. Reconnecting...";
  });
});
