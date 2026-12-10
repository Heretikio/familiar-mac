// A controlled input in our own few lines, the way React-style pages behave
// (DESIGN 15.2): the page keeps its own state, updates it only from input
// events, and puts its state back when the field's value changes without one.
// Every change is posted to the fixture, which logs it.
(function () {
  "use strict";
  var input = document.getElementById("email");
  var echo = document.getElementById("echo");
  var form = document.getElementById("form");
  var state = "";

  function post(kind, value) {
    var h = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.fixture;
    if (h) {
      h.postMessage(JSON.stringify({ control: "web.input", kind: kind, value: value }));
    }
  }

  function render() {
    echo.textContent = "State: " + (state === "" ? "(empty)" : state);
  }

  input.addEventListener("input", function () {
    state = input.value;
    render();
    post("input", state);
  });

  form.addEventListener("submit", function (e) {
    e.preventDefault();
    post("submit", state);
  });

  // A value set without an input event is reverted, as a controlled input is
  // on its next render. Checked often, and before any other change.
  function enforce() {
    if (input.value !== state) {
      var ignored = input.value;
      input.value = state;
      post("reverted", ignored);
    }
  }
  setInterval(enforce, 100);
  input.addEventListener("focus", enforce);
  input.addEventListener("blur", enforce);

  // Used by `familiar-fixture --selftest` only.
  window.fixtureSelftest = function () {
    input.value = "ghost";
    setTimeout(function () {
      enforce();
      input.value = "typed";
      input.dispatchEvent(new Event("input", { bubbles: true }));
      form.requestSubmit();
    }, 300);
  };

  render();
  post("ready", "");
})();
