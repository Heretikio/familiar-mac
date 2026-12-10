// Settings page of Familiar for Mac. It shows what the app tells it and
// proposes changes; the app decides. Stricter changes apply at once; less
// strict ones wait for the native confirmation panel, which only hardware
// input can approve, so nothing this page does can loosen a setting alone.
"use strict";

(function () {
  var state = null;

  function post(msg) {
    try {
      window.webkit.messageHandlers.familiar.postMessage(JSON.stringify(msg));
    } catch (e) {
      // Not inside the app (opened in a browser): nothing to talk to.
    }
  }

  function $(id) {
    return document.getElementById(id);
  }

  function copy(o) {
    return JSON.parse(JSON.stringify(o));
  }

  function propose(change) {
    if (!state) return;
    var s = copy(state.settings);
    change(s);
    post({ type: "propose", settings: s });
  }

  function el(tag, text, cls) {
    var e = document.createElement(tag);
    if (text !== undefined) e.textContent = text;
    if (cls) e.className = cls;
    return e;
  }

  function button(label, onClick, cls) {
    var b = el("button", label, cls || "secondary");
    b.type = "button";
    b.addEventListener("click", onClick);
    return b;
  }

  function fillList(id, items, render, empty) {
    var ul = $(id);
    ul.textContent = "";
    if (!items.length) {
      ul.appendChild(el("li", empty, "empty"));
      return;
    }
    items.forEach(function (it) {
      ul.appendChild(render(it));
    });
  }

  var SELECTS = ["approval", "ask_memory", "takeover", "password_fields", "activation", "client_admission"];

  function render(msg) {
    state = msg;
    var s = msg.settings;
    SELECTS.forEach(function (k) {
      $(k).value = s[k];
    });
    $("user_idle_ms").value = s.user_idle_ms;
    $("audit_retention_days").value = s.audit_retention_days;
    $("audit_lengths_only").checked = !!s.audit_lengths_only;

    var held = $("held");
    if (msg.held && msg.held.length) {
      held.hidden = false;
      var hl = $("held-list");
      hl.textContent = "";
      msg.held.forEach(function (r) {
        hl.appendChild(el("li", r));
      });
    } else {
      held.hidden = true;
    }
    var n = $("notice");
    n.textContent = msg.notice || "";
    n.className = "notice" + (msg.notice && /^Could not/.test(msg.notice) ? " error" : "");

    fillList("refused-apps", s.refused.apps, function (a) {
      var li = el("li");
      var name = el("span", a.label);
      name.appendChild(el("span", a.bundle_id, "sub"));
      if (msg.default_apps.indexOf(a.bundle_id) < 0) name.appendChild(el("span", "added by you", "sub"));
      li.appendChild(name);
      li.appendChild(button("Remove", function () {
        propose(function (x) {
          x.refused.apps = x.refused.apps.filter(function (y) { return y.bundle_id !== a.bundle_id; });
        });
      }));
      return li;
    }, "No apps: only the fixed entries below are refused.");

    fillList("refused-panes", s.refused.settings_panes, function (p) {
      var li = el("li");
      li.appendChild(el("span", p));
      li.appendChild(button("Remove", function () {
        propose(function (x) {
          x.refused.settings_panes = x.refused.settings_panes.filter(function (y) { return y !== p; });
        });
      }));
      return li;
    }, "No panes.");

    fillList("fixed", msg.fixed, function (f) {
      return el("li", f);
    }, "");

    var run = $("running");
    run.textContent = "";
    var first = el("option", "Pick a running app...");
    first.value = "";
    run.appendChild(first);
    msg.running.forEach(function (r) {
      var o = el("option", r.name + " (" + r.bundle_id + ")");
      o.value = r.bundle_id;
      o.dataset.name = r.name;
      run.appendChild(o);
    });

    fillList("remembered", msg.remembered, function (a) {
      var li = el("li");
      var name = el("span", a.name);
      name.appendChild(el("span", "since " + a.allowed_at, "sub"));
      li.appendChild(name);
      li.appendChild(button("Revoke", function () {
        post({ type: "revoke_app", key: a.key });
      }));
      return li;
    }, "None.");

    fillList("clients", msg.clients, function (c) {
      var li = el("li");
      var name = el("span", c.path);
      if (c.identifier) name.appendChild(el("span", c.identifier, "sub"));
      li.appendChild(name);
      li.appendChild(button("Forget", function () {
        post({ type: "forget_client", key: c.key });
      }));
      return li;
    }, "None yet.");
  }

  window.familiarReceive = function (msg) {
    if (msg && msg.type === "state") render(msg);
  };

  document.addEventListener("DOMContentLoaded", function () {
    Array.prototype.forEach.call(document.querySelectorAll(".tabs button"), function (b) {
      b.addEventListener("click", function () {
        Array.prototype.forEach.call(document.querySelectorAll(".tabs button"), function (x) {
          x.setAttribute("aria-selected", x === b ? "true" : "false");
        });
        Array.prototype.forEach.call(document.querySelectorAll(".tab"), function (t) {
          t.hidden = t.id !== "tab-" + b.dataset.tab;
        });
      });
    });
    SELECTS.forEach(function (k) {
      $(k).addEventListener("change", function () {
        var v = $(k).value;
        propose(function (s) { s[k] = v; });
      });
    });
    $("user_idle_ms").addEventListener("change", function () {
      var v = parseInt($("user_idle_ms").value, 10);
      if (!isNaN(v) && v >= 0) propose(function (s) { s.user_idle_ms = v; });
    });
    $("audit_retention_days").addEventListener("change", function () {
      var v = parseInt($("audit_retention_days").value, 10);
      if (!isNaN(v) && v >= 0) propose(function (s) { s.audit_retention_days = v; });
    });
    $("audit_lengths_only").addEventListener("change", function () {
      var v = $("audit_lengths_only").checked;
      propose(function (s) { s.audit_lengths_only = v; });
    });
    $("running").addEventListener("change", function () {
      var o = $("running").selectedOptions[0];
      if (o && o.value) {
        $("add-id").value = o.value;
        $("add-label").value = o.dataset.name || "";
      }
    });
    $("add-app").addEventListener("click", function () {
      var id = $("add-id").value.trim();
      if (!id) return;
      var label = $("add-label").value.trim() || id;
      propose(function (s) { s.refused.apps.push({ bundle_id: id, label: label }); });
      $("add-id").value = "";
      $("add-label").value = "";
    });
    $("add-pane-btn").addEventListener("click", function () {
      var p = $("add-pane").value.trim();
      if (!p) return;
      propose(function (s) { s.refused.settings_panes.push(p); });
      $("add-pane").value = "";
    });
    $("restore").addEventListener("click", function () {
      post({ type: "restore_refused_defaults" });
    });
    $("held-review").addEventListener("click", function () {
      post({ type: "review_held" });
    });
    post({ type: "ready" });
  });
})();
