// TTL Smart Companion — MV3 Browser Bridge v2.1.1 Popup Controller

(() => {
  function initPopup() {
    const wsStatusEl = document.getElementById("wsStatus");
    const tabStatusEl = document.getElementById("tabStatus");
    const versionLabelEl = document.getElementById("versionLabel");
    const ramSaverToggle = document.getElementById("ramSaverToggle");
    const reconnectBtn = document.getElementById("reconnectBtn");
    const portInput = document.getElementById("portInput");
    const tokenInput = document.getElementById("tokenInput");
    const saveAdvancedBtn = document.getElementById("saveAdvancedBtn");
    const feedbackText = document.getElementById("feedbackText");

    function setPill(el, text, kind) {
      if (!el) {
        return;
      }
      el.textContent = text;
      el.className = `pill ${kind}`;
    }

    function setFeedback(text) {
      if (feedbackText) {
        feedbackText.textContent = text;
      }
    }

    function refreshStatus() {
      chrome.runtime.sendMessage({ type: "ttl_get_status" }, (resp) => {
        if (chrome.runtime.lastError || !resp) {
          setPill(wsStatusEl, "Disconnected", "err");
          setPill(tabStatusEl, "Waiting for Live", "warn");
          return;
        }

        if (versionLabelEl) {
          versionLabelEl.textContent = `v${resp.version || "2.1.1"}`;
        }

        if (resp.connected) {
          setPill(wsStatusEl, "Connected", "ok");
        } else if (resp.stoppedAfterMaxRetries) {
          const max = resp.maxWsRetries || 6;
          setPill(wsStatusEl, `Stopped (${max}/${max})`, "err");
        } else {
          setPill(wsStatusEl, "Disconnected", "err");
        }

        if (resp.statusText) {
          setFeedback(resp.statusText);
        } else if (resp.connected) {
          setFeedback("Connected to TTL Smart Companion.");
        }

        if (resp.ready) {
          setPill(tabStatusEl, "Ready", "ok");
        } else {
          setPill(tabStatusEl, "Waiting for Live", "warn");
        }

        if (ramSaverToggle) {
          ramSaverToggle.checked = resp.ramSaverEnabled !== false;
        }
        if (portInput && resp.port && document.activeElement !== portInput) {
          portInput.value = String(resp.port);
        }
        if (
          tokenInput &&
          typeof resp.token === "string" &&
          resp.token.length > 0 &&
          document.activeElement !== tokenInput
        ) {
          tokenInput.value = resp.token;
        }
      });
    }

    if (ramSaverToggle) {
      ramSaverToggle.addEventListener("change", () => {
        const enabled = Boolean(ramSaverToggle.checked);
        chrome.runtime.sendMessage({ type: "ttl_set_ram_saver", enabled }, () => {
          void chrome.runtime.lastError;
          setFeedback(
            enabled ? "RAM-saver filter enabled." : "RAM-saver filter disabled."
          );
        });
      });
    }

    if (reconnectBtn) {
      reconnectBtn.addEventListener("click", () => {
        setFeedback("Reconnecting...");
        chrome.runtime.sendMessage({ type: "ttl_reconnect" }, () => {
          void chrome.runtime.lastError;
          setTimeout(refreshStatus, 400);
        });
      });
    }

    if (saveAdvancedBtn) {
      saveAdvancedBtn.addEventListener("click", async () => {
        const rawPort = portInput ? portInput.value : "";
        const port = Number.parseInt(rawPort, 10) || 17846;
        const token = tokenInput ? tokenInput.value.trim() : "";
        await chrome.storage.local.set({ bridgePort: port, bridgeToken: token });
        chrome.runtime.sendMessage({ type: "ttl_config_updated" }, () => {
          void chrome.runtime.lastError;
          setFeedback("Saved. Reconnecting...");
          setTimeout(refreshStatus, 400);
        });
      });
    }

    refreshStatus();
    setInterval(refreshStatus, 1500);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", initPopup, { once: true });
  } else {
    initPopup();
  }
})();
