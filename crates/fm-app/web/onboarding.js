// Onboarding page of Familiar for Mac. It only shows what the app tells it
// and posts what the person clicked; the app decides everything (the Grant
// message is honoured only after the app's own check that a person clicked).
"use strict";

(function () {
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

  function setDot(id, cls, label) {
    var d = $(id);
    d.className = "dot" + (cls ? " " + cls : "");
    d.setAttribute("aria-label", label);
  }

  function render(s) {
    var ax = !!(s.grants && s.grants.accessibility);
    setDot("ax-dot", ax ? "ok" : "missing", ax ? "granted" : "missing");
    var st = $("ax-status");
    st.textContent = ax
      ? "Granted. Agents can now use Mac apps through Familiar for Mac."
      : "Not granted yet: switch Familiar for Mac on in System Settings > Privacy & Security > Accessibility. Not in that list? Click Grant.";
    st.className = "status" + (ax ? " ok" : "");
    $("ax-grant").disabled = ax;

    var sr = !!(s.grants && s.grants.screen_recording);
    var restart = !!s.restart_needed;
    setDot("sr-dot", sr ? "ok" : "", sr ? "granted" : "not granted");
    $("sr-status").textContent = sr
      ? "Granted. Agents can take screenshots through Familiar for Mac."
      : restart
        ? "After switching Familiar for Mac on in System Settings, click Restart Familiar."
        : "Not granted. Optional: tree tools work without it.";
    $("sr-status").className = "status" + (sr ? " ok" : "");
    $("sr-grant").disabled = sr;
    $("sr-restart").hidden = !restart;

    var r = s.responsibility || {};
    var launch = $("launch");
    if (r.ok === false) {
      launch.hidden = false;
      launch.textContent =
        "Familiar for Mac was started the wrong way, so it does not check or use permissions. Quit it from the menu bar and run familiar-mac doctor.";
    } else {
      launch.hidden = true;
    }

    var t = s.test;
    if (t) {
      setDot("test-dot", t.ok ? "ok" : "bad", t.ok ? "passed" : "failed");
      $("test-status").textContent = (t.ok ? "Passed: " : "Failed: ") + t.detail;
      $("test-status").className = "status" + (t.ok ? " ok" : "");
    }
  }

  // Called by the app: familiarReceive({"type": "state", ...}).
  window.familiarReceive = function (msg) {
    if (msg && msg.type === "state") {
      render(msg);
    }
  };

  document.addEventListener("DOMContentLoaded", function () {
    $("ax-grant").addEventListener("click", function () {
      post({ type: "grant", grant: "accessibility" });
    });
    $("ax-open").addEventListener("click", function () {
      post({ type: "open_pane", grant: "accessibility" });
    });
    $("sr-grant").addEventListener("click", function () {
      post({ type: "grant", grant: "screen_recording" });
    });
    $("sr-open").addEventListener("click", function () {
      post({ type: "open_pane", grant: "screen_recording" });
    });
    $("sr-restart").addEventListener("click", function () {
      post({ type: "restart" });
    });
    $("test-run").addEventListener("click", function () {
      $("test-status").textContent = "Testing...";
      post({ type: "run_test" });
    });
    post({ type: "ready" });
  });
})();
