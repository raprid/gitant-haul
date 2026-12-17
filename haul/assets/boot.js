// 画面を描く前に、覚えておいた表示の状態（サイドバーを畳んでいるか、など）を戻す。
// 描いたあとで切り替えると一瞬ずれて見えるので、これだけは先に読み込む。
(function () {
  try {
    var root = document.documentElement;
    if (localStorage.getItem('gitant.sidebar') === 'collapsed') root.classList.add('sidebar-collapsed');
    if (localStorage.getItem('gitant.tree') === 'hidden') root.classList.add('tree-hidden');
    var width = parseInt(localStorage.getItem('gitant.tree.width'), 10);
    if (width > 0) root.style.setProperty('--tree-width', width + 'px');
  } catch (e) {
    // 保存領域が使えないブラウザでは、いつも開いた状態で始まるだけ。
  }
})();
