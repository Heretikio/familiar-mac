// Activity page of Familiar for Mac. Read-only: it shows what the app sends
// and posts which session and filter the person chose, and the Reveal in
// Finder and Copy as text clicks. Every text from the audit goes in through
// textContent, never as HTML.
"use strict";

(function () {
  var current = null;
  var open = {};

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

  function el(tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined && text !== null) e.textContent = String(text);
    return e;
  }

  function clear(node) {
    while (node.firstChild) node.removeChild(node.firstChild);
  }

  function plural(n, word) {
    return n + " " + word + (n === 1 ? "" : "s");
  }

  function renderSessions(s) {
    var list = $("sessions");
    clear(list);
    $("no-sessions").hidden = s.sessions.length > 0;
    var sel = s.selected ? s.selected.id : null;
    s.sessions.forEach(function (row) {
      var li = el("li", "session" + (row.id === sel ? " selected" : ""));
      li.tabIndex = 0;
      li.setAttribute("role", "button");
      li.appendChild(el("div", "s-client", row.client));
      var meta = el("div", "s-meta");
      meta.appendChild(document.createTextNode(row.started + "  " + plural(row.actions, "action") + "  "));
      if (row.open) meta.appendChild(el("span", "s-open", "open"));
      if (row.refusals > 0) meta.appendChild(el("span", "s-flag", "  " + plural(row.refusals, "refusal")));
      if (row.errors > 0) meta.appendChild(el("span", "s-flag", "  " + plural(row.errors, "error")));
      li.appendChild(meta);
      li.appendChild(el("div", "s-apps", row.apps.length ? row.apps.join(", ") : row.id));
      li.title = row.id;
      function choose() {
        post({ type: "select", session: row.id });
      }
      li.addEventListener("click", choose);
      li.addEventListener("keydown", function (ev) {
        if (ev.key === "Enter" || ev.key === " ") {
          ev.preventDefault();
          choose();
        }
      });
      list.appendChild(li);
    });
  }

  function renderFilters(s) {
    var d = s.selected;
    var app = $("filter-app");
    clear(app);
    var all = el("option", null, "All apps");
    all.value = "";
    app.appendChild(all);
    var apps = d.apps.slice();
    if (s.filter_app && apps.indexOf(s.filter_app) < 0) apps.push(s.filter_app);
    apps.forEach(function (a) {
      var o = el("option", null, a);
      o.value = a;
      app.appendChild(o);
    });
    app.value = s.filter_app || "";
    $("filter-outcome").value = s.filter_outcome || "";
  }

  function renderActions(d) {
    var body = $("actions");
    clear(body);
    $("no-actions").hidden = d.rows.length > 0;
    d.rows.forEach(function (r) {
      var key = d.id + "#" + r.seq;
      var tr = el("tr", "action");
      tr.appendChild(el("td", "time", r.time));
      tr.appendChild(el("td", "app", r.app));
      tr.appendChild(el("td", "tool", r.tool));
      var what = el("td", "what", r.what);
      if (r.typed) {
        what.appendChild(el("div", "typed", r.typed));
      }
      tr.appendChild(what);
      var out = el("td", "outcome");
      out.appendChild(el("span", "badge " + r.outcome, r.outcome_label));
      if (r.flags.length) out.appendChild(el("div", "flags", r.flags.join(", ")));
      tr.appendChild(out);
      tr.title = "#" + r.seq + ": click for details";
      body.appendChild(tr);
      var det = el("tr", "details");
      var td = el("td", null, r.details.length ? r.details.join("\n") : "    no details");
      td.colSpan = 5;
      det.appendChild(td);
      det.hidden = !open[key];
      body.appendChild(det);
      tr.addEventListener("click", function () {
        open[key] = !open[key];
        det.hidden = !open[key];
      });
    });
    var more = $("more");
    if (d.matching > d.rows.length) {
      more.hidden = false;
      more.textContent =
        "Showing the newest " + d.rows.length + " of " + d.matching +
        ". Copy as text or familiar-mac audit show " + d.id + " has them all.";
    } else {
      more.hidden = true;
    }
  }

  function render(s) {
    current = s;
    $("root").textContent = s.root;
    renderSessions(s);
    var d = s.selected;
    $("detail").hidden = !d;
    var note = $("note");
    note.hidden = !s.note;
    note.textContent = s.note || "";
    if (!d) return;
    var header = $("header");
    clear(header);
    d.header.forEach(function (line) {
      header.appendChild(el("p", null, line.replace(/^ +/, "")));
    });
    renderFilters(s);
    renderActions(d);
  }

  function sendFilter() {
    post({
      type: "filter",
      app: $("filter-app").value || null,
      outcome: $("filter-outcome").value || null
    });
  }

  // Called by the app: familiarReceive({"type": "state", ...}).
  window.familiarReceive = function (msg) {
    if (msg && msg.type === "state") {
      render(msg);
    }
  };

  document.addEventListener("DOMContentLoaded", function () {
    $("filter-app").addEventListener("change", sendFilter);
    $("filter-outcome").addEventListener("change", sendFilter);
    $("reveal").addEventListener("click", function () {
      if (current && current.selected) post({ type: "reveal", session: current.selected.id });
    });
    $("copy").addEventListener("click", function () {
      if (current && current.selected) post({ type: "copy", session: current.selected.id });
    });
    post({ type: "ready" });
  });
})();
