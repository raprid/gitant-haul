// gitant の画面は JavaScript なしで全部使える。ここにあるのは入力の補助だけ。
(function () {
  'use strict';

  function tab(label) {
    var button = document.createElement('button');
    button.type = 'button';
    button.textContent = label;
    return button;
  }

  // 画像を送って、その場所を指す Markdown を入力欄に入れる。
  // 貼り付け、ドロップ、「Attach image」のボタンのどれでも同じ。
  function attach(textarea, tabs) {
    var note = document.createElement('span');
    note.className = 'md-note';
    note.setAttribute('role', 'status');
    var input = document.createElement('input');
    input.type = 'file';
    input.accept = 'image/png,image/jpeg,image/gif,image/webp';
    input.multiple = true;
    input.hidden = true;
    var pick = tab('Attach image');
    pick.className = 'md-attach';
    tabs.append(note, pick, input);

    function insert(text) {
      var start = textarea.selectionStart, end = textarea.selectionEnd;
      var before = textarea.value.slice(0, start);
      // 画像は前の文と別の段落にする（同じ段落だと、文の続きに並んでしまう）。
      var lead = !before || /\n\n$/.test(before) ? '' : /\n$/.test(before) ? '\n' : '\n\n';
      textarea.setRangeText(lead + text + '\n', start, end, 'end');
      textarea.dispatchEvent(new Event('input', { bubbles: true }));
    }

    var waiting = 0;
    function send(file) {
      waiting += 1;
      note.textContent = 'Uploading…';
      fetch('/-/uploads', { method: 'POST', body: file })
        .then(function (response) {
          return response.text().then(function (text) {
            if (response.status === 413) throw new Error('The image is larger than 10 MB.');
            if (!response.ok) throw new Error(text.trim() || 'The image could not be uploaded.');
            return text.trim();
          });
        })
        .then(function (url) {
          var name = (file.name || 'image').replace(/\.[^.]*$/, '').replace(/[\[\]\\]/g, '') || 'image';
          insert('![' + name + '](' + url + ')');
          waiting -= 1;
          if (!waiting) note.textContent = '';
        })
        .catch(function (error) {
          waiting -= 1;
          note.textContent = error.message || 'The image could not be uploaded.';
        });
    }

    function images(list) {
      return Array.prototype.filter.call(list || [], function (file) {
        return /^image\//.test(file.type);
      });
    }

    pick.addEventListener('click', function () { input.click(); });
    input.addEventListener('change', function () {
      images(input.files).forEach(send);
      input.value = '';
    });
    textarea.addEventListener('paste', function (event) {
      var files = images(event.clipboardData && event.clipboardData.files);
      if (!files.length) return;
      event.preventDefault();
      files.forEach(send);
    });
    textarea.addEventListener('dragover', function (event) {
      if (event.dataTransfer && Array.prototype.indexOf.call(event.dataTransfer.types, 'Files') !== -1) {
        event.preventDefault();
      }
    });
    textarea.addEventListener('drop', function (event) {
      var files = images(event.dataTransfer && event.dataTransfer.files);
      if (!files.length) return;
      event.preventDefault();
      files.forEach(send);
    });
  }

  // 入力欄の選んだ範囲を置き換える。ブラウザの「元に戻す」が効く方法を先に試す。
  function replaceRange(textarea, start, end, text) {
    textarea.setSelectionRange(start, end);
    var done = false;
    try {
      done = text ? document.execCommand('insertText', false, text) : document.execCommand('delete');
    } catch (e) { /* 下の方法で入れる */ }
    if (!done) {
      textarea.setRangeText(text, start, end, 'end');
      textarea.dispatchEvent(new Event('input', { bubbles: true }));
    }
  }

  // 箇条書き（- * +）や番号付き（1. 1)）の行で改行したら、次の行に同じ印を入れる。
  // 中身が空の項目で改行したら、印を消してリストを終える。
  var ITEM = /^(\s*(?:>\s*)*)([-*+]|\d{1,9}[.)])( +)(\[[ xX]\] +)?/;
  function continueList(textarea) {
    textarea.addEventListener('keydown', function (event) {
      if (event.key !== 'Enter' || event.shiftKey || event.ctrlKey || event.metaKey || event.altKey) return;
      // 日本語などの変換を確定する Enter には手を出さない。
      if (event.isComposing || event.keyCode === 229) return;
      var at = textarea.selectionStart;
      if (at !== textarea.selectionEnd) return;
      var value = textarea.value;
      var lineStart = value.lastIndexOf('\n', at - 1) + 1;
      var match = ITEM.exec(value.slice(lineStart, at));
      if (!match) return;
      var lineEnd = value.indexOf('\n', at);
      if (lineEnd === -1) lineEnd = value.length;
      event.preventDefault();
      if (match[0].length === at - lineStart && !value.slice(at, lineEnd).trim()) {
        replaceRange(textarea, lineStart, lineEnd, '');
        return;
      }
      var marker = match[2];
      var number = /^(\d+)([.)])$/.exec(marker);
      if (number) marker = (parseInt(number[1], 10) + 1) + number[2];
      replaceRange(textarea, at, at, '\n' + match[1] + marker + match[3] + (match[4] ? '[ ] ' : ''));
    });
  }

  // Markdown の入力欄に Write / Preview の切り替えを付ける。
  function enhance(textarea) {
    if (textarea.dataset.enhanced) return;
    textarea.dataset.enhanced = '1';

    var box = document.createElement('div');
    box.className = 'md-editor';
    var tabs = document.createElement('div');
    tabs.className = 'md-tabs';
    var write = tab('Write');
    var preview = tab('Preview');
    var pane = document.createElement('div');
    pane.className = 'md-preview markdown';
    pane.hidden = true;

    textarea.parentNode.insertBefore(box, textarea);
    tabs.append(write, preview);
    box.append(tabs, textarea, pane);

    function show(previewing) {
      write.classList.toggle('active', !previewing);
      preview.classList.toggle('active', previewing);
      if (previewing) pane.style.minHeight = textarea.offsetHeight + 'px';
      textarea.hidden = previewing;
      pane.hidden = !previewing;
    }
    show(false);

    write.addEventListener('click', function () {
      show(false);
      textarea.focus();
    });

    preview.addEventListener('click', function () {
      show(true);
      if (!textarea.value.trim()) {
        pane.textContent = 'Nothing to preview.';
        return;
      }
      pane.textContent = 'Loading…';
      fetch('/-/markdown', { method: 'POST', body: new URLSearchParams({ body: textarea.value }) })
        .then(function (response) {
          if (!response.ok) throw new Error(response.status);
          return response.text();
        })
        .then(function (html) {
          // サーバーが保存後の表示と同じ処理（生の HTML を無効化）で作った HTML。
          pane.innerHTML = html;
          drawDiagrams(pane);
        })
        .catch(function () {
          pane.textContent = 'The preview could not be loaded.';
        });
    });

    attach(textarea, tabs);
    continueList(textarea);

    // 必須の入力欄が Preview の裏に隠れたままだと、ブラウザが未入力の場所を示せない。
    textarea.addEventListener('invalid', function () {
      show(false);
    });
  }

  // data-copy="<入力欄の id>" のボタンで、その入力欄の中身をクリップボードへ写す。
  // ボタンは JavaScript が動くときだけ出す（無ければ入力欄から手で写せる）。
  function copyButton(button) {
    var source = document.getElementById(button.dataset.copy);
    if (!source || !navigator.clipboard) return;
    button.hidden = false;
    button.addEventListener('click', function () {
      navigator.clipboard.writeText(source.value).then(function () {
        button.classList.add('copied');
        setTimeout(function () { button.classList.remove('copied'); }, 1500);
      });
    });
  }
  document.querySelectorAll('button[data-copy]').forEach(copyButton);

  // data-copy-text="<写す文字>" のボタンは、その文字をそのまま写す（差分のファイルの場所）。
  // 折りたたみの見出しの中にあるので、押しても折りたたみは動かさない。
  document.querySelectorAll('button[data-copy-text]').forEach(function (button) {
    if (!navigator.clipboard) return;
    button.hidden = false;
    button.addEventListener('click', function (event) {
      event.preventDefault();
      event.stopPropagation();
      navigator.clipboard.writeText(button.dataset.copyText).then(function () {
        button.classList.add('copied');
        setTimeout(function () { button.classList.remove('copied'); }, 1500);
      });
    });
  });

  // ダイアログを指して開いたとき（`#open-in-editor`）は、そのダイアログを開いて見せる。
  (function () {
    var target = window.location.hash.length > 1 ? document.getElementById(window.location.hash.slice(1)) : null;
    if (!target || target.tagName !== 'DIALOG' || typeof target.showModal !== 'function' || target.open) return;
    target.showModal();
    // 閉じたら、読み込み直しても開き直さないよう、URL から印を外す。
    target.addEventListener('close', function () {
      if (window.history && window.history.replaceState) {
        window.history.replaceState(null, '', window.location.pathname + window.location.search);
      }
    }, { once: true });
  })();

  // ワーカーが何かを用意しているあいだの欄: 済むまで、その欄だけを読み込み直す（書きかけの文は消さない）。
  document.querySelectorAll('[data-refresh-while-running][id]').forEach(function (box) {
    if (!window.fetch || !window.DOMParser) return;
    var id = box.id;
    var again = function () {
      fetch(window.location.pathname + window.location.search)
        .then(function (response) { return response.ok ? response.text() : Promise.reject(); })
        .then(function (html) {
          var fresh = new DOMParser().parseFromString(html, 'text/html').getElementById(id);
          if (!fresh) return;
          if (fresh.hasAttribute('data-refresh-while-running')) {
            setTimeout(again, 2000);
            return;
          }
          var current = document.getElementById(id);
          if (!current) return;
          current.replaceWith(fresh);
          fresh.querySelectorAll('button[data-copy]').forEach(copyButton);
        })
        .catch(function () { setTimeout(again, 5000); });
    };
    setTimeout(again, 1500);
  });

  // review の画面: タイトルが画面の外へ出たら、固定したタブの上に状態とタイトルを出す。
  document.querySelectorAll('[data-sticky-title]').forEach(function (bar) {
    var title = document.getElementById(bar.dataset.stickyTitle);
    if (!title || !('IntersectionObserver' in window)) return;
    // 上に固定している帯（上のバーと、広い画面ではパンくず）に隠れたら、外へ出たとみなす。
    var crumbs = document.querySelector('.crumbbar');
    var covered = 48 + (crumbs && getComputedStyle(crumbs).position === 'sticky' ? crumbs.offsetHeight : 0);
    new IntersectionObserver(function (entries) {
      entries.forEach(function (entry) {
        bar.classList.toggle('is-stuck', !entry.isIntersecting);
      });
    }, { rootMargin: '-' + covered + 'px 0px 0px 0px' }).observe(title);
  });

  // 覚えておく表示の状態。保存領域が使えなくても、その場の切り替えはできる。
  var remember = function (key, value) {
    try {
      if (value) localStorage.setItem(key, value); else localStorage.removeItem(key);
    } catch (e) { /* 覚えられないだけ */ }
  };

  // サイドバーを畳む／広げる。畳んだときは文字が見えないので、アイコンに名前（title）を付ける。
  document.querySelectorAll('button[data-sidebar-toggle]').forEach(function (button) {
    var root = document.documentElement;
    var links = Array.prototype.slice.call(document.querySelectorAll('.sidebar .sidenav a, .sidebar .place'));
    links.forEach(function (link) {
      var count = link.querySelector('.count');
      var text = link.textContent.replace(count ? count.textContent : '', '').trim();
      link.dataset.label = count ? text + ' (' + count.textContent.trim() + ')' : text;
    });
    var apply = function () {
      var collapsed = root.classList.contains('sidebar-collapsed');
      button.setAttribute('aria-expanded', collapsed ? 'false' : 'true');
      button.title = collapsed ? 'Expand sidebar' : 'Collapse sidebar';
      links.forEach(function (link) {
        if (collapsed) link.title = link.dataset.label; else link.removeAttribute('title');
      });
    };
    button.hidden = false;
    apply();
    button.addEventListener('click', function () {
      var collapsed = root.classList.toggle('sidebar-collapsed');
      remember('gitant.sidebar', collapsed ? 'collapsed' : '');
      apply();
    });
  });

  // 変更されたファイルの木の幅を、木と差分のあいだの細い帯で変える。
  // - 帯を左右に引くと、幅が変わる（覚えておく）。狭く引きすぎて離すと、畳まれる
  // - 引かずに押すと、畳む／開く。開くときは、畳む前の幅に戻る
  // - キーボードでは、左右の矢印で幅を変え、Enter で畳む／開く
  document.querySelectorAll('button[data-tree-toggle]').forEach(function (handle) {
    var root = document.documentElement;
    var tree = handle.parentNode.querySelector('.file-tree');
    if (!tree) return;
    var rem = parseFloat(getComputedStyle(root).fontSize) || 16;
    var SHUT_BELOW = 10 * rem;
    var shut = function () { return root.classList.contains('tree-hidden'); };
    var most = function () { return Math.max(SHUT_BELOW, window.innerWidth / 2); };
    var apply = function () {
      var label = shut() ? 'Show the file tree' : 'Drag to resize the file tree, or click to hide it';
      handle.setAttribute('aria-expanded', shut() ? 'false' : 'true');
      handle.title = label;
      handle.setAttribute('aria-label', label);
      handle.firstElementChild.textContent = shut() ? '›' : '‹';
    };
    var setShut = function (value) {
      root.classList.toggle('tree-hidden', value);
      remember('gitant.tree', value ? 'hidden' : '');
      apply();
    };
    var setWidth = function (width, keep) {
      root.style.setProperty('--tree-width', Math.round(width) + 'px');
      if (keep) remember('gitant.tree.width', String(Math.round(width)));
    };
    // 覚えてある幅（畳む前の幅）に戻す。覚えていなければ、スタイルシートの標準の幅。
    var restoreWidth = function () {
      var kept = 0;
      try { kept = parseInt(localStorage.getItem('gitant.tree.width'), 10) || 0; } catch (e) { /* 標準の幅で */ }
      if (kept > 0) setWidth(kept, false); else root.style.removeProperty('--tree-width');
    };
    handle.hidden = false;
    apply();

    var drag = null;
    handle.addEventListener('pointerdown', function (event) {
      if (event.button !== 0) return;
      drag = { x: event.clientX, from: shut() ? 0 : tree.getBoundingClientRect().width, width: 0, moved: false };
      drag.width = drag.from;
      handle.setPointerCapture(event.pointerId);
      event.preventDefault();
    });
    handle.addEventListener('pointermove', function (event) {
      if (!drag) return;
      var delta = event.clientX - drag.x;
      if (!drag.moved && Math.abs(delta) < 4) return;
      if (!drag.moved) {
        drag.moved = true;
        root.classList.add('tree-dragging');
        // 畳んであるところから引いたら、開きながら幅を決める。
        root.classList.remove('tree-hidden');
      }
      drag.width = Math.max(0, Math.min(most(), drag.from + delta));
      setWidth(drag.width, false);
      root.classList.toggle('tree-closing', drag.width < SHUT_BELOW);
    });
    var finish = function (event) {
      if (!drag) return;
      var done = drag;
      drag = null;
      if (handle.hasPointerCapture && handle.hasPointerCapture(event.pointerId)) handle.releasePointerCapture(event.pointerId);
      root.classList.remove('tree-dragging', 'tree-closing');
      if (!done.moved) {
        // 引かずに押した: 畳む／開く。
        if (event.type === 'pointerup') setShut(!shut());
        return;
      }
      if (done.width < SHUT_BELOW) {
        restoreWidth();
        setShut(true);
      } else {
        setWidth(done.width, true);
        setShut(false);
      }
    };
    handle.addEventListener('pointerup', finish);
    handle.addEventListener('pointercancel', finish);
    // マウスやタッチの分は上で済ませた。ここに来るのは、キーボード（Enter / Space）で押したとき。
    handle.addEventListener('click', function (event) {
      if (event.detail === 0) setShut(!shut());
    });
    handle.addEventListener('keydown', function (event) {
      if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
      event.preventDefault();
      var step = (event.key === 'ArrowRight' ? 1 : -1) * rem;
      if (shut()) {
        if (step > 0) { restoreWidth(); setShut(false); }
        return;
      }
      var width = tree.getBoundingClientRect().width + step;
      if (width < SHUT_BELOW) { setShut(true); return; }
      setWidth(Math.min(most(), width), true);
    });
  });

  // 変更されたファイルの木: 名前での絞り込みと、いま見ているファイルの強調。
  // どちらも JavaScript が動くときだけ（無くても、木とリンクはそのまま使える）。
  document.querySelectorAll('input[data-tree-filter]').forEach(function (input) {
    var tree = input.closest('.file-tree');
    if (!tree) return;
    var files = Array.prototype.slice.call(tree.querySelectorAll('a.tree-file'));
    var dirs = Array.prototype.slice.call(tree.querySelectorAll('details.tree-dir'));
    var empty = tree.querySelector('.tree-empty');
    input.hidden = false;
    input.addEventListener('input', function () {
      var words = input.value.toLowerCase().split(/\s+/).filter(Boolean);
      var shown = 0;
      files.forEach(function (file) {
        var path = (file.dataset.path || '').toLowerCase();
        var match = words.every(function (word) { return path.indexOf(word) !== -1; });
        file.hidden = !match;
        if (match) shown += 1;
      });
      // 見せるファイルが1つも無いディレクトリは隠す。絞り込み中は、残ったものを開いて見せる。
      dirs.forEach(function (dir) {
        var any = dir.querySelector('a.tree-file:not([hidden])');
        dir.hidden = !any;
        if (any && words.length) dir.open = true;
      });
      if (empty) empty.hidden = shown > 0;
    });

    var current = null;
    var mark = function (id) {
      var next = tree.querySelector('a.tree-file[href="#' + id + '"]');
      if (!next || next === current) return;
      if (current) current.classList.remove('current');
      next.classList.add('current');
      current = next;
    };
    if ('IntersectionObserver' in window) {
      var observer = new IntersectionObserver(function (entries) {
        entries.forEach(function (entry) {
          if (entry.isIntersecting) mark(entry.target.id);
        });
      }, { rootMargin: '-15% 0px -70% 0px' });
      document.querySelectorAll('.changes-main > .diff-file').forEach(function (panel) { observer.observe(panel); });
    }
  });

  // review のブランチを開くコマンドのダイアログ: VS Code で開くものと、ターミナルを開くものを、押したボタンで
  // 切り替える。作業ツリーの用意を頼んだあとで開き直されたときも、同じほうを出す。
  (function () {
    var dialog = document.getElementById('open-in-editor');
    if (!dialog) return;
    var KEY = 'gitant-editor-mode';
    try { if (sessionStorage.getItem(KEY) === 'terminal') dialog.dataset.mode = 'terminal'; } catch (e) { /* VS Code のまま */ }
    var menus = document.querySelectorAll('.editor-menu');
    var shut = function () { menus.forEach(function (menu) { menu.open = false; }); };
    document.querySelectorAll('button[data-editor-mode]').forEach(function (button) {
      button.addEventListener('click', function () {
        dialog.dataset.mode = button.dataset.editorMode;
        try { sessionStorage.setItem(KEY, button.dataset.editorMode); } catch (e) { /* 覚えないだけ */ }
        shut();
      });
    });
    document.addEventListener('click', function (event) {
      if (!event.target.closest || !event.target.closest('.editor-menu')) shut();
    });
    document.addEventListener('keydown', function (event) { if (event.key === 'Escape') shut(); });
  })();

  // 押すと確認のダイアログを開くボタン。ダイアログの中のフォームが、確認済みとして送る。
  document.querySelectorAll('button[data-confirm-dialog]').forEach(function (button) {
    var dialog = document.getElementById(button.dataset.confirmDialog);
    if (!dialog || typeof dialog.showModal !== 'function') return;
    // 決めた言葉を打つまで、送るボタンを押せなくするダイアログ（取り返しのつかない操作）。
    var word = dialog.querySelector('input[data-confirm-word]');
    var submit = dialog.querySelector('[data-confirm-submit]');
    var check = function () {
      if (word && submit) submit.disabled = word.value.trim() !== word.dataset.confirmWord;
    };
    if (word) word.addEventListener('input', check);
    button.addEventListener('click', function (event) {
      event.preventDefault();
      if (word) word.value = '';
      check();
      dialog.showModal();
      if (word) word.focus();
    });
    dialog.querySelectorAll('[data-dialog-close]').forEach(function (close) {
      close.addEventListener('click', function () { dialog.close(); });
    });
  });

  // Markdown の入力欄で Cmd+Enter（Windows / Linux では Ctrl+Enter）を押すと、そのフォームを送る。
  document.addEventListener('keydown', function (event) {
    if (event.key !== 'Enter' || !(event.metaKey || event.ctrlKey) || event.shiftKey || event.altKey) return;
    // 日本語などの変換の途中なら、確定のための Enter なので送らない。
    if (event.isComposing || event.keyCode === 229) return;
    var textarea = event.target;
    if (!textarea || !textarea.matches || !textarea.matches('textarea[data-markdown]') || !textarea.form) return;
    event.preventDefault();
    // 必須の入力が空なら、ボタンを押したときと同じように、ブラウザが知らせて送らない。
    if (typeof textarea.form.requestSubmit === 'function') textarea.form.requestSubmit(); else textarea.form.submit();
  });

  document.querySelectorAll('textarea[data-markdown]').forEach(function (textarea) {
    if (textarea.dataset.markdown === 'lazy') {
      // 返信欄はスレッドの数だけあるので、使い始めたものにだけ付ける。
      // ふだんは1行で、選ぶと幅いっぱいの入力欄に広がる。Cancel で1行に戻る（書いた文は残す）。
      var foot = textarea.closest('.thread-foot');
      var cancel = null;
      var open = function () {
        if (!textarea.dataset.enhanced) {
          enhance(textarea);
          if (foot) {
            cancel = document.createElement('button');
            cancel.type = 'button';
            cancel.className = 'button';
            cancel.textContent = 'Cancel';
            textarea.form.append(cancel);
            cancel.addEventListener('click', function () {
              // Preview を見ていたら、入力欄に戻してから畳む。
              var write = textarea.form.querySelector('.md-tabs button');
              if (write) write.click();
              textarea.blur();
              foot.classList.remove('is-open');
              textarea.rows = 1;
              textarea.style.height = '';
            });
          }
          textarea.focus();
        }
        if (foot && !foot.classList.contains('is-open')) {
          foot.classList.add('is-open');
          textarea.rows = 6;
        }
      };
      textarea.addEventListener('focus', open);
    } else {
      enhance(textarea);
    }
  });

  // コメントの「…」のメニュー。Copy link は、そのコメントへのリンクをクリップボードへ写す
  // （JavaScript が無ければ、そのコメントへ移るだけなので、アドレス欄から写せる）。
  // 何か選ぶか、外を押すか、Esc で閉じる。
  document.addEventListener('click', function (event) {
    var target = event.target.closest ? event.target : null;
    var inside = target ? target.closest('.note-menu') : null;
    document.querySelectorAll('.note-menu[open]').forEach(function (menu) {
      if (menu !== inside) menu.open = false;
    });
    var item = target ? target.closest('.note-menu li a') : null;
    if (!item) return;
    if (!item.hasAttribute('data-copy-link')) { inside.open = false; return; }
    if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || !navigator.clipboard) return;
    event.preventDefault();
    // いま見ているページの中のそのコメント。入力欄を開くための印などは付けない。
    var link = location.origin + location.pathname + item.getAttribute('href');
    navigator.clipboard.writeText(link).then(function () {
      var label = item.textContent;
      item.textContent = 'Copied';
      item.classList.add('copied');
      setTimeout(function () {
        item.textContent = label;
        item.classList.remove('copied');
        inside.open = false;
      }, 1000);
    });
  });
  // 開いた中身は画面に対して置く。スレッドの枠や差分の横スクロールの枠に切り取られないように。
  // 下に入りきらなければ上へ開く。画面が動いたら閉じる（置いた場所がずれるので）。
  document.addEventListener('toggle', function (event) {
    var menu = event.target;
    if (!menu.classList || !menu.classList.contains('note-menu') || !menu.open) return;
    var list = menu.querySelector('ul');
    var at = menu.querySelector('summary').getBoundingClientRect();
    list.style.position = 'fixed';
    list.style.left = 'auto';
    list.style.right = (document.documentElement.clientWidth - at.right) + 'px';
    var below = at.bottom + 4;
    var fits = below + list.offsetHeight <= window.innerHeight;
    list.style.top = (fits ? below : Math.max(4, at.top - 4 - list.offsetHeight)) + 'px';
  }, true);
  var closeMenus = function () {
    document.querySelectorAll('.note-menu[open]').forEach(function (menu) { menu.open = false; });
  };
  window.addEventListener('scroll', closeMenus, { capture: true, passive: true });
  window.addEventListener('resize', closeMenus);
  document.addEventListener('keydown', function (event) {
    if (event.key !== 'Escape') return;
    document.querySelectorAll('.note-menu[open]').forEach(function (menu) {
      menu.open = false;
      menu.querySelector('summary').focus();
    });
  });

  // review と issue の Edit: 編集画面へ移らず、いまの画面の見出しの下に、同じフォームを開く。
  // フォームは編集画面から読む（題・説明・ブランチの選択など、そのときどきの中身ごと）。保存も
  // ここから送り、済んだらいまの画面を読み直す。読めなかったときと JavaScript が無いときは、
  // これまでどおり編集画面へ移る。
  document.addEventListener('click', function (event) {
    var link = event.target.closest ? event.target.closest('.heading .actions a.button') : null;
    if (!link || !/\/-\/(reviews|issues)\/\d+\/edit$/.test(link.pathname)) return;
    if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    if (!window.fetch || !window.DOMParser || !window.FormData) return;
    event.preventDefault();
    var opened = document.querySelector('.edit-in-place');
    if (opened) {
      var first = opened.querySelector('input[name="title"]');
      if (first) first.focus();
      return;
    }
    if (link.dataset.loading) return;
    link.dataset.loading = '1';

    var box = document.createElement('div');
    box.className = 'edit-in-place panel';
    var description = document.querySelector('.panel.description');
    var close = function () {
      box.remove();
      if (description) description.hidden = false;
    };
    // 編集画面の HTML から、フォーム（とエラーの文）を取り出して、ここに置く。
    var mount = function (html) {
      var page = new DOMParser().parseFromString(html, 'text/html');
      var form = page.querySelector('form.form');
      if (!form || !form.querySelector('[name="title"]')) throw new Error('no form');
      form = document.adoptNode(form);
      var error = page.querySelector('p.error');
      box.textContent = '';
      if (error) box.append(document.adoptNode(error));
      box.append(form);
      form.querySelectorAll('textarea[data-markdown]').forEach(enhance);
      form.querySelectorAll('.actions a.button').forEach(function (cancel) {
        cancel.addEventListener('click', function (cancelled) {
          if (cancelled.button || cancelled.metaKey || cancelled.ctrlKey) return;
          cancelled.preventDefault();
          close();
        });
      });
      form.addEventListener('submit', function (submitted) {
        submitted.preventDefault();
        var save = form.querySelector('button[type="submit"]');
        if (save) save.disabled = true;
        fetch(form.action, { method: 'POST', body: new URLSearchParams(new FormData(form)) })
          .then(function (response) {
            // 保存できたら、対象のページへ送り返される。できなければ、フォームがエラーつきで返ってくる。
            var saved = response.ok && response.redirected && !/\/edit$/.test(new URL(response.url).pathname);
            if (saved) { location.reload(); return null; }
            return response.text().then(mount);
          })
          .catch(function () {
            // その場では送れなかった。ふつうの送信に任せる（編集画面と同じ動き）。
            HTMLFormElement.prototype.submit.call(form);
          });
      });
    };

    fetch(link.href)
      .then(function (response) {
        if (!response.ok) throw new Error(response.status);
        return response.text();
      })
      .then(function (html) {
        mount(html);
        var anchor = document.querySelector('.review-body') || link.closest('.review-head') || link.closest('.heading');
        if (anchor.classList.contains('review-body')) anchor.prepend(box); else anchor.after(box);
        if (description) description.hidden = true;
        var title = box.querySelector('input[name="title"]');
        if (title) title.focus({ preventScroll: true });
        box.scrollIntoView({ block: 'nearest' });
      })
      .catch(function () { location.href = link.href; })
      .then(function () { delete link.dataset.loading; });
  });

  // コメントの Edit: 編集画面へ移らず、そのコメントの場所で、投稿するときと同じ入力欄を開く。
  // いまの本文は編集画面から読む（表示用の HTML からは元の Markdown に戻せない）。
  // 読めなかったときと JavaScript が無いときは、これまでどおり編集画面へ移る。
  document.addEventListener('click', function (event) {
    var link = event.target.closest ? event.target.closest('.note-actions a') : null;
    if (!link || !/\/notes\/\d+\/edit$/.test(link.pathname)) return;
    // 別のタブで開く操作は、そのまま編集画面を開く。
    if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    var note = link.closest('.note');
    var view = note ? note.querySelector('.markdown') : null;
    if (!note || !view || !window.fetch || !window.DOMParser) return;
    event.preventDefault();
    var opened = note.querySelector('.note-edit textarea');
    if (opened) {
      opened.focus();
      return;
    }
    if (note.dataset.editing) return;
    note.dataset.editing = '1';

    fetch(link.href)
      .then(function (response) {
        if (!response.ok) throw new Error(response.status);
        return response.text();
      })
      .then(function (html) {
        var source = new DOMParser().parseFromString(html, 'text/html').querySelector('form textarea[name="body"]');
        if (!source) throw new Error('no form');

        var form = document.createElement('form');
        form.method = 'post';
        form.action = link.href;
        form.className = 'form note-edit';
        // 保存したあと、いま見ている画面（Changes など）のこのコメントへ戻る。
        var thread = note.closest('.thread');
        var from = thread ? thread.querySelector('input[name="return_to"]') : null;
        var back = document.createElement('input');
        back.type = 'hidden';
        back.name = 'return_to';
        back.value = from ? from.value : '';
        var textarea = document.createElement('textarea');
        textarea.name = 'body';
        textarea.rows = 6;
        textarea.required = true;
        textarea.setAttribute('aria-label', 'Comment');
        textarea.setAttribute('data-markdown', '');
        textarea.value = source.value;
        var actions = document.createElement('div');
        actions.className = 'actions';
        var save = document.createElement('button');
        save.type = 'submit';
        save.className = 'button primary';
        save.textContent = 'Save changes';
        var cancel = document.createElement('button');
        cancel.type = 'button';
        cancel.className = 'button';
        cancel.textContent = 'Cancel';
        actions.append(save, cancel);
        form.append(back, textarea, actions);

        view.hidden = true;
        view.after(form);
        enhance(textarea);
        textarea.focus();
        textarea.setSelectionRange(textarea.value.length, textarea.value.length);

        cancel.addEventListener('click', function () {
          form.remove();
          view.hidden = false;
          delete note.dataset.editing;
        });
      })
      .catch(function () {
        window.location.href = link.href;
      });
  });

  // コメントの Delete: 確認の画面へ移らず、その場でダイアログを開いて確かめる。
  // 消したあとは同じ画面を読み込み直し、見ていた位置に戻す。
  // ダイアログを出せないときと JavaScript が無いときは、これまでどおり確認の画面へ移る。
  var SCROLL_KEY = 'gitant-scroll-after-delete';
  try {
    var kept = JSON.parse(sessionStorage.getItem(SCROLL_KEY) || 'null');
    sessionStorage.removeItem(SCROLL_KEY);
    if (kept && kept.path === window.location.pathname + window.location.search && !window.location.hash) {
      window.scrollTo(0, kept.y);
    }
  } catch (e) { /* 位置を戻せないだけ。 */ }

  document.addEventListener('click', function (event) {
    var link = event.target.closest ? event.target.closest('.note-actions a') : null;
    if (!link || !/\/notes\/\d+\/delete$/.test(link.pathname)) return;
    if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    var note = link.closest('.note');
    var thread = note ? note.closest('.thread') : null;
    if (!note || !thread || typeof HTMLDialogElement !== 'function') return;
    event.preventDefault();

    // スレッドの最初のコメントを消すと、スレッドごと消える。
    var whole = !note.classList.contains('reply-note');
    var replies = thread.querySelectorAll('.note').length - 1;

    var dialog = document.createElement('dialog');
    dialog.className = 'dialog';
    var form = document.createElement('form');
    form.method = 'post';
    form.action = link.href;
    var title = document.createElement('h2');
    title.textContent = whole ? 'Delete this thread?' : 'Delete this comment?';
    var what = document.createElement('p');
    if (!whole) {
      what.textContent = 'Only this comment is deleted. The rest of the thread stays.';
    } else if (replies > 0) {
      what.textContent = 'This is the first comment of its thread, so the whole thread is deleted, including its '
        + replies + (replies === 1 ? ' reply.' : ' replies.');
    } else {
      what.textContent = 'This is the first comment of its thread, so the whole thread is deleted.';
    }
    var warning = document.createElement('p');
    var strong = document.createElement('strong');
    strong.textContent = 'This cannot be undone.';
    warning.append(strong);
    var hidden = function (name, value) {
      var input = document.createElement('input');
      input.type = 'hidden';
      input.name = name;
      input.value = value;
      return input;
    };
    var from = thread.querySelector('input[name="return_to"]');
    var actions = document.createElement('div');
    actions.className = 'actions';
    var cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.className = 'button';
    cancel.textContent = 'Cancel';
    var submit = document.createElement('button');
    submit.type = 'submit';
    submit.className = 'button destructive';
    submit.textContent = 'Delete permanently';
    actions.append(cancel, submit);
    // step=2 は「確かめ終わった」の印。このダイアログが、その確認にあたる。
    form.append(title, what, warning, hidden('step', '2'), hidden('return_to', from ? from.value : ''), actions);
    dialog.append(form);
    document.body.append(dialog);

    note.classList.add('is-deleting');
    cancel.addEventListener('click', function () { dialog.close(); });
    dialog.addEventListener('close', function () {
      note.classList.remove('is-deleting');
      dialog.remove();
    });
    form.addEventListener('submit', function () {
      submit.disabled = true;
      try {
        sessionStorage.setItem(SCROLL_KEY, JSON.stringify({
          path: window.location.pathname + window.location.search,
          y: window.scrollY
        }));
      } catch (e) { /* 位置を覚えられないだけ。 */ }
    });
    dialog.showModal();
    // うっかり Enter で消えないように、最初は Cancel を選んでおく。
    cancel.focus();
  });

  // エラーになった依頼のやり直し。画面を移動させず、そのコメントの依頼の表示だけを差し替える。
  document.addEventListener('submit', function (event) {
    var form = event.target;
    if (!form.classList || !form.classList.contains('job-retry')) return;
    var note = form.closest('.note');
    if (!note || !note.id || !window.fetch) return;
    event.preventDefault();
    var button = form.querySelector('button');
    if (button) button.disabled = true;
    // 返ってくるのは、やり直したあとの同じ画面。
    fetch(form.action, { method: 'POST', body: new URLSearchParams(new FormData(form)) })
      .then(function (response) { return response.ok ? response.text() : Promise.reject(); })
      .then(function (html) {
        var fresh = new DOMParser().parseFromString(html, 'text/html').getElementById(note.id);
        var jobs = fresh && fresh.querySelector('.agent-jobs');
        var current = note.querySelector('.agent-jobs');
        if (!jobs || !current) return Promise.reject();
        current.replaceWith(jobs);
        // やり直すと、コメントの時刻も頼み直した時刻になる。
        var when = fresh.querySelector('header > .muted');
        var shown = note.querySelector('header > .muted');
        if (when && shown) shown.replaceWith(when);
      })
      .catch(function () { location.reload(); });
  });

  // 本文のチェックボックス: 編集画面を開かずに、押すだけで本文の `[ ]` と `[x]` を書き換える。
  // 順番と個数を送り、本文がほかで変わっていたら、サーバーは何も書き換えない。
  document.querySelectorAll('[data-tasks]').forEach(function (box) {
    if (!window.fetch) return;
    var inputs = Array.prototype.slice.call(box.querySelectorAll('input[type="checkbox"]'));
    var lock = function (locked) {
      inputs.forEach(function (input) { input.disabled = locked; });
    };
    var warn = function (text) {
      var note = box.querySelector('.tasks-stale') || document.createElement('p');
      note.className = 'error tasks-stale';
      note.textContent = text;
      box.append(note);
    };
    inputs.forEach(function (input, index) {
      input.addEventListener('change', function () {
        lock(true);
        var sent = { index: index, count: inputs.length, checked: input.checked ? '1' : '0' };
        fetch(box.dataset.tasks, { method: 'POST', body: new URLSearchParams(sent) })
          .then(function (response) {
            if (response.status === 204) {
              lock(false);
              return;
            }
            // 本文がほかで書き換わっている。押す前に戻し、押せないままにする。
            input.checked = !input.checked;
            warn(response.status === 409
              ? 'This text was changed elsewhere. Reload the page to check its boxes.'
              : 'The box could not be saved.');
            if (response.status !== 409) lock(false);
          })
          .catch(function () {
            input.checked = !input.checked;
            warn('The box could not be saved.');
            lock(false);
          });
      });
    });
    lock(false);
  });

  // Markdown の中の図: ```mermaid と ```plantuml（```puml）のコードブロックを、図に置き換える。
  // 元の文は、図の下の「Source」で見られる。描けなかったときは、コードのまま残して理由を添える。
  // mermaid は本体（大きい）を、図があるページでだけ読み込んで、ブラウザの中で描く。
  // PlantUML はサーバーに描いてもらい、画像として出す（SVG の中のスクリプトは動かない）。
  var mermaidLoading = null;
  var diagramCount = 0;
  var diagramQueue = Promise.resolve();

  function loadMermaid() {
    if (!mermaidLoading) {
      mermaidLoading = new Promise(function (resolve, reject) {
        var script = document.createElement('script');
        script.src = '/-/assets/mermaid.js';
        script.onload = function () {
          if (!window.mermaid) { reject(new Error('mermaid could not be loaded.')); return; }
          var dark = !document.documentElement.classList.contains('print-doc') &&
            window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches;
          // strict: 図の中の文字は HTML として解釈させず、クリックで動く仕掛けも使わせない。
          window.mermaid.initialize({ startOnLoad: false, securityLevel: 'strict', theme: dark ? 'dark' : 'default' });
          resolve(window.mermaid);
        };
        script.onerror = function () { reject(new Error('mermaid could not be loaded.')); };
        document.head.appendChild(script);
      });
    }
    return mermaidLoading;
  }

  function placeDiagram(pre, kind, view) {
    var figure = document.createElement('figure');
    figure.className = 'diagram ' + kind;
    var source = document.createElement('details');
    source.className = 'diagram-source';
    var summary = document.createElement('summary');
    summary.textContent = 'Source';
    source.appendChild(summary);
    pre.parentNode.replaceChild(figure, pre);
    figure.appendChild(view);
    source.appendChild(pre);
    figure.appendChild(source);
  }

  function failDiagram(pre, name, error) {
    var note = document.createElement('p');
    note.className = 'diagram-error';
    var reason = String((error && error.message) || error || '').split('\n')[0].slice(0, 300);
    note.textContent = 'This ' + name + ' diagram could not be drawn' + (reason ? ': ' + reason : '.');
    if (pre.parentNode) pre.parentNode.insertBefore(note, pre.nextSibling);
  }

  function drawMermaid(pre, text) {
    var id = 'mermaid-diagram-' + (diagramCount += 1);
    return loadMermaid().then(function (mermaid) {
      return mermaid.render(id, text);
    }).then(function (result) {
      var view = document.createElement('div');
      view.className = 'diagram-view';
      view.innerHTML = result.svg;
      placeDiagram(pre, 'mermaid', view);
    }).catch(function (error) {
      // 失敗したとき、mermaid は誤りの絵をページの末尾に残すことがある。
      ['d' + id, id].forEach(function (left) {
        var element = document.getElementById(left);
        if (element) element.remove();
      });
      failDiagram(pre, 'mermaid', error);
    });
  }

  function drawPlantuml(pre, text) {
    return fetch('/-/plantuml', { method: 'POST', body: new URLSearchParams({ body: text }) })
      .then(function (response) {
        if (response.ok) return response.text();
        return response.text().then(function (reason) { throw new Error(reason || response.status); });
      })
      .then(function (svg) {
        return new Promise(function (resolve) {
          var image = document.createElement('img');
          image.alt = 'PlantUML diagram';
          image.onload = image.onerror = function () { resolve(); };
          // 画像として出す（ページの制限で、画像は自分のサーバーのものと data: だけが通る）。
          image.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(svg);
          var view = document.createElement('div');
          view.className = 'diagram-view';
          view.appendChild(image);
          placeDiagram(pre, 'plantuml', view);
        });
      })
      .catch(function (error) { failDiagram(pre, 'PlantUML', error); });
  }

  // root の中の図を描く。描き終わったら（失敗も含めて）決着する Promise を返す。
  function drawDiagrams(root) {
    var blocks = root.querySelectorAll(
      '.markdown pre > code.language-mermaid, .markdown pre > code.language-plantuml, .markdown pre > code.language-puml');
    Array.prototype.forEach.call(blocks, function (code) {
      var pre = code.parentNode;
      if (pre.dataset.diagram) return;
      pre.dataset.diagram = 'drawn';
      var text = code.textContent;
      var draw = code.classList.contains('language-mermaid') ? drawMermaid : drawPlantuml;
      // 1 枚ずつ順に描く。
      diagramQueue = diagramQueue.then(function () { return draw(pre, text); });
    });
    return diagramQueue;
  }

  var diagramsDrawn = drawDiagrams(document);

  // 印刷用のページ: 図と画像が出そろったら、印刷の画面を開く（そこで PDF に保存する）。ボタンでも開ける。
  document.querySelectorAll('[data-print]').forEach(function (button) {
    button.addEventListener('click', function () { window.print(); });
  });
  var sheet = document.querySelector('[data-print-auto]');
  if (sheet) diagramsDrawn.then(function () {
    var pending = Array.prototype.filter.call(sheet.querySelectorAll('img'), function (image) { return !image.complete; });
    var open = function () { setTimeout(function () { window.print(); }, 150); };
    var left = pending.length;
    if (!left) open();
    pending.forEach(function (image) {
      var done = function () { left -= 1; if (!left) open(); };
      image.addEventListener('load', done, { once: true });
      image.addEventListener('error', done, { once: true });
    });
  });
  // 行コメントの入力欄の Cancel は、ページを開き直さずにその場で欄を閉じる（見ていた場所を動かさない）。
  document.addEventListener('click', function (event) {
    var cancel = event.target.closest ? event.target.closest('form.line-form .actions a') : null;
    if (!cancel || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey) return;
    event.preventDefault();
    var form = cancel.closest('form');
    var row = form.closest('tr.inline');
    var table = form.closest('table');
    form.remove();
    // 同じ行にスレッドが無ければ、行ごと片付ける。
    if (row && !row.querySelector('.thread')) row.remove();
    if (table) table.querySelectorAll('tr.selected').forEach(function (tr) { tr.classList.remove('selected'); });
    // アドレスからも「この行に書こうとしている」印を外す（読み込み直しても欄が戻らないように）。
    var url = new URL(location.href);
    ['cpath', 'cside', 'cline', 'sside', 'sline'].forEach(function (name) { url.searchParams.delete(name); });
    url.hash = '';
    history.replaceState(null, '', url);
  });

  // 差分で、行の左の印を押したまま別の行まで引くと、その範囲にコメントを書ける。
  // 入力欄を開いたあと、別の行の印を Shift を押しながら押しても、そこまでの範囲になる。
  // 範囲は1つの hunk の中だけ。印を1回押すだけなら、これまでどおりその1行。
  (function () {
    var first = null;   // 押し始めた行
    var last = null;    // いま指している行
    var dragged = false;

    function anchor(tr) { return tr && tr.querySelector(':scope > .act > a'); }
    function rowOf(target) {
      var tr = target && target.closest ? target.closest('table.diff.commentable > tbody > tr') : null;
      return tr && !tr.classList.contains('inline') && !tr.classList.contains('hunk') ? tr : null;
    }
    // a から b までの行（上から順）。別のファイルや別の hunk にまたがるなら null。
    function between(a, b) {
      if (a.parentNode !== b.parentNode) return null;
      var from = a, to = b;
      if (a !== b && (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_PRECEDING)) { from = b; to = a; }
      var rows = [];
      for (var tr = from; tr; tr = tr.nextElementSibling) {
        if (tr.classList.contains('hunk')) return null;
        if (!tr.classList.contains('inline')) rows.push(tr);
        if (tr === to) return rows;
      }
      return null;
    }
    function paint(rows) {
      document.querySelectorAll('tr.selecting').forEach(function (tr) { tr.classList.remove('selecting', 'edge'); });
      (rows || []).forEach(function (tr) { tr.classList.add('selecting'); });
      // 印は、範囲の上の端と下の端にだけ見せる。
      if (rows && rows.length) {
        rows[0].classList.add('edge');
        rows[rows.length - 1].classList.add('edge');
      }
    }
    // 入力欄を開く（ページを開き直す）。開き直したあとも、その行が画面の同じ高さに見えるようにする。
    var KEEP = 'gitant-line-form-top';
    function go(url, row) {
      url.hash = '';
      try { sessionStorage.setItem(KEEP, String(row.getBoundingClientRect().top)); } catch (error) { /* 高さを保てないだけ */ }
      location.assign(url);
    }
    (function () {
      var top = null;
      try { top = sessionStorage.getItem(KEEP); sessionStorage.removeItem(KEEP); } catch (error) { return; }
      if (top === null) return;
      // 開いた入力欄か、いま送ったコメント（送ったあとは `#note-…` へ戻ってくる）。
      var form = document.getElementById('new-comment');
      var sent = /^#note-\d+$/.test(location.hash) ? document.getElementById(location.hash.slice(1)) : null;
      var inline = (form || sent) && (form || sent).closest('tr.inline');
      var row = inline && inline.previousElementSibling;
      if (!row) return;
      var settle = function () { window.scrollBy(0, row.getBoundingClientRect().top - Number(top)); };
      settle();
      // すぐ書き始められるように入力欄へ（そこへ画面を動かさずに）。
      var area = form && form.querySelector('textarea');
      if (area) area.focus({ preventScroll: true });
      // 上の帯の高さがスクロールで変わるので、落ち着いてからもう一度合わせる。
      requestAnimationFrame(function () { requestAnimationFrame(settle); });
      // ブラウザーが `#note-…` へ動かすのは読み込みの終わりのこともあるので、そのあとにも合わせる。
      if (sent) window.addEventListener('load', function () { settle(); requestAnimationFrame(settle); });
    })();
    // コメントを送ったあとも、その行が画面の同じ高さに見えるようにする。
    document.addEventListener('submit', function (event) {
      var form = event.target.closest ? event.target.closest('form.line-form') : null;
      var inline = form && form.closest('tr.inline');
      var row = inline && inline.previousElementSibling;
      if (!row) return;
      try { sessionStorage.setItem(KEEP, String(row.getBoundingClientRect().top)); } catch (error) { /* 高さを保てないだけ */ }
    });

    // 範囲の最初と最後は、コメントを付けられる行（印のある行）に寄せる。
    function open(rows) {
      var marked = rows.filter(anchor);
      if (marked.length < 2) return false;
      var start = new URL(anchor(marked[0]).href).searchParams;
      var url = new URL(anchor(marked[marked.length - 1]).href);
      url.searchParams.set('sside', start.get('cside'));
      url.searchParams.set('sline', start.get('cline'));
      go(url, marked[marked.length - 1]);
      return true;
    }

    document.addEventListener('mousedown', function (event) {
      if (event.button !== 0 || event.shiftKey || event.metaKey || event.ctrlKey) return;
      var link = event.target.closest ? event.target.closest('table.diff.commentable .act > a') : null;
      if (!link) return;
      first = last = rowOf(link);
      dragged = false;
      // リンクを引きずったり、文字を選んだりしない。
      event.preventDefault();
    });
    document.addEventListener('mouseover', function (event) {
      if (!first) return;
      var tr = rowOf(event.target);
      if (!tr || tr === last) return;
      var rows = between(first, tr);
      if (!rows) return;
      last = tr;
      dragged = last !== first;
      document.documentElement.classList.toggle('selecting-lines', dragged);
      paint(dragged ? rows : null);
    });
    document.addEventListener('mouseup', function () {
      if (!first) return;
      var rows = dragged ? between(first, last) : null;
      first = last = null;
      document.documentElement.classList.remove('selecting-lines');
      if (!rows || !open(rows)) paint(null);
    });
    document.addEventListener('click', function (event) {
      var link = event.target.closest ? event.target.closest('table.diff.commentable .act > a') : null;
      if (!link) return;
      // 引いて選んだ直後の click（押した行の上で放したとき）は、1行の入力欄を開かない。
      if (dragged) { dragged = false; event.preventDefault(); return; }
      if (event.button !== 0 || event.metaKey || event.ctrlKey) return;
      if (!event.shiftKey) {
        // 1行だけのときも、見ている場所を動かさない。
        event.preventDefault();
        go(new URL(link.href), rowOf(link));
        return;
      }
      var form = document.getElementById('new-comment');
      var table = link.closest('table.diff');
      if (!form || !table.contains(form)) return;
      // いまの範囲の最初の行、無ければ入力欄のすぐ上の行から。
      var from = table.querySelector('tr.selected') || form.closest('tr.inline').previousElementSibling;
      var rows = from && between(from, rowOf(link));
      if (rows && open(rows)) event.preventDefault();
    });
  })();
})();
