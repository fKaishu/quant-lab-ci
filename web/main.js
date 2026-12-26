const { core } = window.__TAURI__;
document.getElementById('hit').addEventListener('pointerdown', () => core.invoke('clicked'));
core.invoke('loaded');
