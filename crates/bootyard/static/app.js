// bootyard UI helpers: modal, tabs, search, toasts, folder picker, copy
// buttons and dependent toggles. Everything degrades to plain links and
// forms without JavaScript.
(function () {
  "use strict";

  function $(sel, root) { return (root || document).querySelector(sel); }
  function $$(sel, root) { return Array.prototype.slice.call((root || document).querySelectorAll(sel)); }

  // ---- modal: htmx loads content into #modal-content, we open the dialog.
  function modal() { return document.getElementById("modal"); }
  function isModalTarget(e) { return e.detail.target && e.detail.target.id === "modal-content"; }
  document.addEventListener("htmx:beforeSwap", function (e) {
    var m = modal();
    if (m && isModalTarget(e) && !m.open && e.detail.shouldSwap) m.showModal();
  });
  document.addEventListener("htmx:afterSwap", function (e) {
    init(e.detail.target);
    // Keep a table filter applied when its rows are refreshed.
    $$("[data-filter]").forEach(function (i) {
      if (i.value) i.dispatchEvent(new Event("input"));
    });
    var m = modal();
    if (!m || !isModalTarget(e)) return;
    if (!m.open) m.showModal();
    var a = document.activeElement;
    var typing = a && m.contains(a) && /INPUT|TEXTAREA|SELECT/.test(a.tagName);
    if (!typing) {
      var first = $("input:not([type=hidden]):not([type=radio]):not([type=checkbox]), textarea", m);
      if (first) first.focus();
    }
  });

  document.addEventListener("click", function (e) {
    var close = e.target.closest("[data-close]");
    if (close) { var m = modal(); if (m) m.close(); }
    var m2 = modal();
    if (m2 && e.target === m2) m2.close(); // click on the backdrop
    var burger = e.target.closest("[data-nav-toggle]");
    if (burger) document.querySelector(".shell").classList.toggle("nav-open");

    // Folder picker: [data-pick] puts its value into the path field.
    var pick = e.target.closest("[data-pick]");
    if (pick) {
      e.preventDefault();
      var input = document.getElementById(pick.getAttribute("data-pick-target") || "share-path");
      if (input) {
        input.value = pick.getAttribute("data-pick");
        input.dispatchEvent(new Event("change", { bubbles: true }));
      }
      var panel = pick.closest("[data-picker]");
      if (panel) panel.hidden = true;
    }
    var open = e.target.closest("[data-picker-open]");
    if (open) {
      var p = document.getElementById(open.getAttribute("data-picker-open"));
      if (p) p.hidden = false;
    }

    // Copy buttons.
    var copy = e.target.closest("[data-copy]");
    if (copy && navigator.clipboard) {
      e.preventDefault();
      navigator.clipboard.writeText(copy.getAttribute("data-copy")).then(function () {
        copy.classList.add("copied");
        setTimeout(function () { copy.classList.remove("copied"); }, 1200);
      });
    }
  });

  // ---- tabs
  function initTabs(root) {
    $$("[data-tabs]", root).forEach(function (tabs) {
      if (tabs.dataset.ready) return;
      tabs.dataset.ready = "1";
      var buttons = $$("[role=tab]", tabs);
      function show(id) {
        buttons.forEach(function (b) {
          var on = b.getAttribute("aria-controls") === id;
          b.setAttribute("aria-selected", on ? "true" : "false");
          var p = document.getElementById(b.getAttribute("aria-controls"));
          if (p) p.hidden = !on;
        });
      }
      buttons.forEach(function (b) {
        b.addEventListener("click", function () { show(b.getAttribute("aria-controls")); });
      });
      // Open the first tab with an error, else the first tab.
      var withErr = buttons.filter(function (b) { return b.querySelector(".err-dot"); })[0];
      if (buttons.length) show((withErr || buttons[0]).getAttribute("aria-controls"));
    });
  }

  // ---- dependent fields: [data-requires="name"] is enabled only while the
  // checkbox is on; [data-requires="name=value"] while a radio or select
  // has that value. With data-hide the block is hidden instead of dimmed.
  function initDeps(root) {
    $$("[data-requires]", root).forEach(function (el) {
      if (el.dataset.depReady) return;
      el.dataset.depReady = "1";
      var spec = el.getAttribute("data-requires").split("=");
      var form = el.closest("form") || document;
      var controls = $$("[name='" + spec[0] + "']", form);
      function on() {
        return controls.some(function (c) {
          if (c.type === "checkbox") return c.checked;
          if (c.type === "radio") return c.checked && (spec.length < 2 || c.value === spec[1]);
          return spec.length < 2 ? !!c.value : c.value === spec[1];
        });
      }
      function sync() {
        var enabled = on();
        el.classList.toggle("is-disabled", !enabled);
        if (el.hasAttribute("data-hide")) el.hidden = !enabled;
        $$("input, select, textarea", el).forEach(function (i) { i.disabled = !enabled; });
      }
      controls.forEach(function (c) { c.addEventListener("change", sync); });
      sync();
      // Disabled fields aren't submitted; re-enable them on submit so their
      // values are kept for later.
      var f = el.closest("form");
      if (f) {
        var undisable = function () { $$("input, select, textarea", el).forEach(function (i) { i.disabled = false; }); };
        f.addEventListener("submit", undisable);
        f.addEventListener("htmx:configRequest", undisable);
      }
    });
  }

  // ---- search filter on tables
  function initSearch(root) {
    $$("[data-filter]", root).forEach(function (input) {
      var target = document.querySelector(input.getAttribute("data-filter"));
      if (!target) return;
      var empty = document.querySelector(input.getAttribute("data-filter-empty"));
      input.addEventListener("input", function () {
        var q = input.value.trim().toLowerCase();
        var shown = 0;
        $$("tbody tr", target).forEach(function (tr) {
          var hit = !q || tr.textContent.toLowerCase().indexOf(q) !== -1;
          tr.hidden = !hit;
          if (hit) shown++;
        });
        if (empty) empty.hidden = shown !== 0;
      });
    });
  }

  document.addEventListener("keydown", function (e) {
    if (e.key === "/" && !/INPUT|TEXTAREA|SELECT/.test(document.activeElement.tagName)) {
      var s = $("[data-filter]");
      if (s) { e.preventDefault(); s.focus(); }
    }
  });

  // ---- toasts
  function initToasts(root) {
    $$(".toast", root).forEach(function (t) {
      if (t.dataset.ready) return;
      t.dataset.ready = "1";
      var btn = $("[data-dismiss]", t);
      function hide() { t.classList.add("hide"); setTimeout(function () { t.parentNode && t.parentNode.removeChild(t); }, 260); }
      if (btn) btn.addEventListener("click", hide);
      if (t.classList.contains("ok")) setTimeout(hide, 5000);
    });
  }

  function toast(kind, text) {
    var box = $(".toasts");
    if (!box) return;
    var t = document.createElement("div");
    t.className = "toast " + kind;
    t.setAttribute("role", "status");
    var b = document.createElement("div");
    b.className = "body";
    b.textContent = text;
    t.appendChild(b);
    var x = document.createElement("button");
    x.className = "icon-btn";
    x.setAttribute("data-dismiss", "");
    x.setAttribute("aria-label", "Dismiss");
    x.textContent = "×";
    t.appendChild(x);
    box.appendChild(t);
    initToasts(box);
  }
  document.addEventListener("htmx:responseError", function (e) {
    toast("bad", "Request failed (" + e.detail.xhr.status + "). Reload the page and try again.");
  });
  document.addEventListener("htmx:sendError", function () {
    toast("bad", "Can't reach bootyard. Is it running?");
  });

  // ---- small text files read into a form field (answer files)
  function initFileTo(root) {
    $$("input[type=file][data-file-to]", root).forEach(function (input) {
      if (input.dataset.ready) return;
      input.dataset.ready = "1";
      input.addEventListener("change", function () {
        var f = input.files && input.files[0];
        if (!f) return;
        if (f.size > 60000) { toast("bad", "That file is too large (60 KB at most)."); return; }
        var r = new FileReader();
        r.onload = function () {
          var t = document.getElementById(input.dataset.fileTo);
          if (t) t.value = r.result;
          var n = document.getElementById(input.dataset.nameTo);
          if (n && !n.value) n.value = f.name.replace(/[^A-Za-z0-9._-]/g, "_");
        };
        r.readAsText(f);
      });
    });
  }


  // ---- themed dropdowns: the native <select> stays in the form (hidden) and
  // a button + listbox drawn with the page's own styles replaces it.
  var openSelect = null;
  function closeSelect(focusBtn) {
    if (!openSelect) return;
    var o = openSelect; openSelect = null;
    o.list.hidden = true;
    o.wrap.classList.remove("open", "up");
    o.btn.setAttribute("aria-expanded", "false");
    if (focusBtn) o.btn.focus();
  }
  function enhanceSelect(sel) {
    if (sel.dataset.enhanced || sel.multiple || sel.hasAttribute("data-native")) return;
    sel.dataset.enhanced = "1";
    var wrap = document.createElement("div");
    wrap.className = "cselect";
    var btn = document.createElement("button");
    btn.type = "button";
    btn.className = "cselect-btn";
    btn.setAttribute("aria-haspopup", "listbox");
    btn.setAttribute("aria-expanded", "false");
    var label = sel.getAttribute("aria-label");
    if (sel.id) {
      var l = document.querySelector("label[for='" + sel.id + "']");
      if (l) { l.addEventListener("click", function (e) { e.preventDefault(); btn.focus(); }); label = label || l.textContent.trim(); }
    }
    if (label) btn.setAttribute("aria-label", label);
    var val = document.createElement("span");
    val.className = "cselect-val";
    btn.appendChild(val);
    var list = document.createElement("ul");
    list.className = "cselect-list";
    list.setAttribute("role", "listbox");
    list.hidden = true;
    sel.parentNode.insertBefore(wrap, sel);
    wrap.appendChild(sel);
    wrap.appendChild(btn);
    wrap.appendChild(list);
    sel.tabIndex = -1;
    sel.setAttribute("aria-hidden", "true");
    var active = -1;
    function items() { return $$("li[role=option]", list); }
    function build() {
      list.innerHTML = "";
      Array.prototype.forEach.call(sel.options, function (o, i) {
        var li = document.createElement("li");
        li.setAttribute("role", "option");
        li.id = (sel.id || sel.name || "sel") + "-opt-" + i;
        li.textContent = o.textContent;
        li.dataset.index = i;
        if (o.disabled) li.setAttribute("aria-disabled", "true");
        list.appendChild(li);
      });
    }
    function sync() {
      var o = sel.options[sel.selectedIndex];
      val.textContent = o ? o.textContent : "";
      btn.disabled = sel.disabled;
      items().forEach(function (li, i) { li.setAttribute("aria-selected", i === sel.selectedIndex ? "true" : "false"); });
    }
    function setActive(i) {
      var its = items();
      if (!its.length) return;
      active = Math.max(0, Math.min(its.length - 1, i));
      its.forEach(function (li, j) { li.classList.toggle("active", j === active); });
      btn.setAttribute("aria-activedescendant", its[active].id);
      its[active].scrollIntoView({ block: "nearest" });
    }
    function open() {
      if (sel.disabled) return;
      closeSelect(false);
      build(); sync();
      list.hidden = false;
      wrap.classList.add("open");
      btn.setAttribute("aria-expanded", "true");
      // Open upwards when there's no room below.
      var r = btn.getBoundingClientRect();
      wrap.classList.toggle("up", window.innerHeight - r.bottom < Math.min(list.scrollHeight, 280) + 16 && r.top > window.innerHeight - r.bottom);
      openSelect = { wrap: wrap, btn: btn, list: list };
      setActive(sel.selectedIndex);
    }
    function choose(i) {
      var o = sel.options[i];
      if (!o || o.disabled) return;
      var changed = sel.selectedIndex !== i;
      sel.selectedIndex = i;
      sync();
      closeSelect(true);
      if (changed) sel.dispatchEvent(new Event("change", { bubbles: true }));
    }
    var typed = "", typedAt = 0;
    btn.addEventListener("click", function () { if (wrap.classList.contains("open")) closeSelect(true); else open(); });
    btn.addEventListener("keydown", function (e) {
      var isOpen = wrap.classList.contains("open");
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        if (!isOpen) { open(); return; }
        setActive(active + (e.key === "ArrowDown" ? 1 : -1));
      } else if (e.key === "Home" && isOpen) { e.preventDefault(); setActive(0); }
      else if (e.key === "End" && isOpen) { e.preventDefault(); setActive(items().length - 1); }
      else if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        if (isOpen) choose(active); else open();
      } else if (e.key === "Escape" && isOpen) { e.preventDefault(); closeSelect(true); }
      else if (e.key === "Tab" && isOpen) { closeSelect(false); }
      else if (e.key.length === 1) {
        // Type to jump to an entry.
        var now = Date.now();
        typed = (now - typedAt > 700 ? "" : typed) + e.key.toLowerCase();
        typedAt = now;
        var opts = sel.options;
        for (var i = 0; i < opts.length; i++) {
          if (opts[i].textContent.trim().toLowerCase().indexOf(typed) === 0) {
            if (isOpen) setActive(i); else { sel.selectedIndex = i; sync(); sel.dispatchEvent(new Event("change", { bubbles: true })); }
            break;
          }
        }
      }
    });
    list.addEventListener("mousedown", function (e) { e.preventDefault(); });
    list.addEventListener("click", function (e) {
      var li = e.target.closest("li[role=option]");
      if (li) choose(+li.dataset.index);
    });
    list.addEventListener("mousemove", function (e) {
      var li = e.target.closest("li[role=option]");
      if (li && +li.dataset.index !== active) setActive(+li.dataset.index);
    });
    sel.addEventListener("change", sync);
    sel._sync = sync;
    build(); sync();
  }
  document.addEventListener("click", function (e) {
    if (openSelect && !openSelect.wrap.contains(e.target)) closeSelect(false);
  });
  window.addEventListener("resize", function () { closeSelect(false); });
  function initSelects(root) { $$("select", root).forEach(enhanceSelect); }

  // ---- themed confirmation dialog (instead of the browser's confirm()).
  function askConfirm(text, okLabel, danger) {
    return new Promise(function (resolve) {
      var d = document.getElementById("confirm");
      if (!d) { resolve(window.confirm(text)); return; }
      $("[data-confirm-text]", d).textContent = text;
      var ok = $("[data-confirm-ok]", d);
      ok.textContent = okLabel || "OK";
      ok.className = "btn " + (danger ? "danger-solid" : "primary");
      function done(v) {
        d.removeEventListener("close", onClose);
        ok.removeEventListener("click", onOk);
        if (d.open) d.close();
        resolve(v);
      }
      function onOk() { done(true); }
      function onClose() { done(false); }
      ok.addEventListener("click", onOk);
      d.addEventListener("close", onClose);
      d.showModal();
      ok.focus();
    });
  }
  document.addEventListener("htmx:confirm", function (e) {
    var q = e.detail.question;
    if (!q) return;
    e.preventDefault();
    var el = e.detail.elt;
    askConfirm(q, el.getAttribute("data-confirm-ok"), el.hasAttribute("data-danger")).then(function (yes) {
      if (yes) e.detail.issueRequest(true);
    });
  });
  document.addEventListener("submit", function (e) {
    var f = e.target;
    var q = f.getAttribute && f.getAttribute("data-confirm");
    if (!q || f.dataset.confirmed) return;
    e.preventDefault();
    askConfirm(q, f.getAttribute("data-confirm-ok"), f.hasAttribute("data-danger")).then(function (yes) {
      if (yes) { f.dataset.confirmed = "1"; f.submit(); }
    });
  }, true);

  // ---- settings forms: a save bar that says whether anything changed.
  function formState(f) {
    return $$("input, select, textarea", f).filter(function (i) { return i.name && i.name !== "csrf"; }).map(function (i) {
      if (i.type === "checkbox" || i.type === "radio") return i.name + "=" + i.value + ":" + i.checked;
      return i.name + "=" + i.value;
    }).join("&");
  }
  function initSavebars(root) {
    $$("form[data-savebar]", root).forEach(function (f) {
      if (f.dataset.ready) return;
      f.dataset.ready = "1";
      var start = formState(f);
      var bar = $(".savebar", f);
      var save = $("[data-save]", f);
      var submitting = false;
      function check() {
        var dirty = formState(f) !== start;
        f.classList.toggle("dirty", dirty);
        if (save) save.disabled = !dirty;
      }
      f.addEventListener("input", check);
      f.addEventListener("change", check);
      f.addEventListener("reset", function () {
        setTimeout(function () {
          $$("select", f).forEach(function (s) { if (s._sync) s._sync(); });
          $$("input, select", f).forEach(function (i) { i.dispatchEvent(new Event("change")); });
          check();
        }, 0);
      });
      f.addEventListener("submit", function () { submitting = true; });
      window.addEventListener("beforeunload", function (e) {
        if (!submitting && f.classList.contains("dirty")) { e.preventDefault(); e.returnValue = ""; }
      });
      check();
    });
  }

  // ---- filter forms that apply as soon as a control changes
  function initAutosubmit(root) {
    $$("form[data-autosubmit]", root).forEach(function (f) {
      if (f.dataset.ready) return;
      f.dataset.ready = "1";
      $$("select, input[type=checkbox]", f).forEach(function (c) {
        c.addEventListener("change", function () { f.submit(); });
      });
    });
  }

  function init(root) {
    initSelects(root);
    initSavebars(root);
    initAutosubmit(root);
    initFileTo(root);
    initTabs(root);
    initDeps(root);
    initSearch(root);
    initToasts(root);
  }
  document.addEventListener("DOMContentLoaded", function () { init(document); });
})();
