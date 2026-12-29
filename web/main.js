const { core, event } = window.__TAURI__;
document.getElementById('hit').addEventListener('pointerdown', () => core.invoke('clicked'));

// こまの検査。合図のたびに数える輪を1つ足し、輪ごとに来たこまの数を知らせ続ける。円の色も、こまで変える
const counts = [];
let ticks = 0,
  round = 0;
const add = () => {
  const i = counts.push(0) - 1,
    mine = round;
  const step = () => {
    if (mine !== round) return;
    counts[i]++;
    document.getElementById('hit').style.background = counts[i] % 40 < 20 ? '#f00' : '#00f';
    requestAnimationFrame(step);
  };
  requestAnimationFrame(step);
  if (i === 0) setInterval(() => core.invoke('counted', { counts, ticks: ++ticks, visible: document.visibilityState === 'visible' }), 100);
};
Promise.all([event.listen('add', add), event.listen('stop', () => round++)]).then(() => core.invoke('loaded'));
