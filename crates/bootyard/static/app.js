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
    initAutosubmit(root);
    initFileTo(root);
    initTabs(root);
    initDeps(root);
    initSearch(root);
    initToasts(root);
  }
  document.addEventListener("DOMContentLoaded", function () { init(document); });
})();
