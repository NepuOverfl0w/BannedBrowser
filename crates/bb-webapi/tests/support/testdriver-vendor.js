// The WPT runner's testdriver vendor file (it replaces resources/testdriver-vendor.js).
//
// WebDriver input, emulated with `__bbTestDriver(target, type, init)`, which dispatches a
// trusted event as real input would (bb-webapi installs it only for test runners). Each
// event goes out in a task of its own, as a browser's input events do.
//
// This runner has no layout, text editing or focus navigation (those live in bb-engine).
// So a click goes to the element it names, with no hit testing and no scrolling into view.
// Keys send key events only: they don't type into text controls or move focus with Tab.
// The other test_driver commands keep testdriver.js's "unimplemented" rejection.
(function () {
  "use strict";
  const dispatch = self.__bbTestDriver;
  const internal = self.test_driver_internal;
  if (typeof dispatch !== "function" || !internal) {
    return;
  }
  internal.in_automation = true;

  const task = () => new Promise(resolve => setTimeout(resolve, 0));
  const BUTTON_MASK = [1, 4, 2, 8, 16];
  const state = {buttons: 0, target: null, shift: false, ctrl: false, alt: false, meta: false};

  function modifiers() {
    return {shiftKey: state.shift, ctrlKey: state.ctrl, altKey: state.alt, metaKey: state.meta};
  }

  function fire(target, type, init) {
    return dispatch(target, type, Object.assign({view: window}, modifiers(), init));
  }

  function pointerInit(target, button, buttons, pointerType, detail) {
    return {
      bubbles: true, cancelable: true, composed: true, button, buttons, detail,
      pointerId: pointerType === "mouse" ? 1 : 2, pointerType, isPrimary: true,
      pressure: buttons ? 0.5 : 0, width: 1, height: 1,
    };
  }

  // Mousedown's default action: focus the nearest focusable inclusive ancestor.
  function focusFor(target) {
    for (let n = target; n && n.nodeType === 1; n = n.parentElement || (n.getRootNode() || {}).host) {
      if (typeof n.focus === "function") {
        n.focus();
        if (n.getRootNode().activeElement === n || document.activeElement === n) {
          return;
        }
      }
    }
  }

  async function pointerDown(target, button, pointerType) {
    state.buttons |= BUTTON_MASK[button] || 0;
    const mouse = fire(target, "pointerdown", pointerInit(target, button, state.buttons, pointerType, 0));
    await task();
    if (pointerType === "mouse" && mouse) {
      const init = {bubbles: true, cancelable: true, composed: true, button, buttons: state.buttons, detail: 1};
      if (fire(target, "mousedown", init)) {
        focusFor(target);
      }
      await task();
      if (button === 2) {
        fire(target, "contextmenu", Object.assign({}, init, {buttons: state.buttons}));
        await task();
      }
    }
    return mouse;
  }

  async function pointerUp(target, button, pointerType, downTarget, mouse) {
    state.buttons &= ~(BUTTON_MASK[button] || 0);
    fire(target, "pointerup", pointerInit(target, button, state.buttons, pointerType, 0));
    await task();
    const init = {bubbles: true, cancelable: true, composed: true, button, buttons: state.buttons, detail: 1};
    if (pointerType === "mouse" && mouse) {
      fire(target, "mouseup", init);
      await task();
    }
    if (target === downTarget) {
      fire(target, button === 0 ? "click" : "auxclick", init);
      await task();
    }
  }

  async function click(element, button) {
    const mouse = await pointerDown(element, button, "mouse");
    await pointerUp(element, button, "mouse", element, mouse);
  }

  internal.click = function (element) {
    return click(element, 0);
  };

  // testdriver.js checks that the element is in view through layout; there is none here.
  self.test_driver.click = function (element) {
    if (!element || !element.isConnected) {
      return Promise.reject(new Error("element not in a document"));
    }
    return internal.click(element, {x: 0, y: 0});
  };

  // WebDriver's normalized key values (WebDriver §17.4.2).
  const KEYS = {
    "": "Unidentified", "": "Cancel", "": "Help", "": "Backspace",
    "": "Tab", "": "Clear", "": "Enter", "": "Enter", "": "Shift",
    "": "Control", "": "Alt", "": "Pause", "": "Escape", "": " ",
    "": "PageUp", "": "PageDown", "": "End", "": "Home",
    "": "ArrowLeft", "": "ArrowUp", "": "ArrowRight", "": "ArrowDown",
    "": "Insert", "": "Delete", "": ";", "": "=", "": "*",
    "": "+", "": ",", "": "-", "": ".", "": "/", "": "Meta",
    "": "Shift", "": "Control", "": "Alt", "": "Meta",
  };
  for (let i = 0; i < 10; i++) {
    KEYS[String.fromCharCode(0xE01A + i)] = String(i);
  }
  for (let i = 1; i <= 12; i++) {
    KEYS[String.fromCharCode(0xE030 + i)] = "F" + i;
  }

  function keyInit(raw) {
    const key = KEYS[raw] || raw;
    let code = "";
    if (/^[a-z]$/i.test(key)) {
      code = "Key" + key.toUpperCase();
    } else if (/^[0-9]$/.test(key)) {
      code = "Digit" + key;
    } else if (key === " ") {
      code = "Space";
    } else if (key.length > 1) {
      code = key;
    }
    const keyCode = /^[a-z0-9]$/i.test(key) ? key.toUpperCase().charCodeAt(0)
      : ({Enter: 13, Tab: 9, Backspace: 8, Escape: 27, " ": 32}[key] || 0);
    return {key, code, keyCode, bubbles: true, cancelable: true, composed: true};
  }

  function keyTarget() {
    let t = document.activeElement || document.body || document.documentElement;
    while (t && t.shadowRoot && t.shadowRoot.activeElement) {
      t = t.shadowRoot.activeElement;
    }
    return t;
  }

  function setModifier(key, down) {
    if (key === "Shift") state.shift = down;
    if (key === "Control") state.ctrl = down;
    if (key === "Alt") state.alt = down;
    if (key === "Meta") state.meta = down;
  }

  async function keyDown(raw) {
    const init = keyInit(raw);
    setModifier(init.key, true);
    const target = keyTarget();
    const go = fire(target, "keydown", init);
    await task();
    // UI Events §5.6.2 (legacy keypress): keys that produce a character, and Enter.
    if (go && (init.key.length === 1 || init.key === "Enter")) {
      const charCode = init.key === "Enter" ? 13 : init.key.charCodeAt(0);
      fire(target, "keypress", Object.assign({}, init, {charCode}));
      await task();
    }
  }

  async function keyUp(raw) {
    const init = keyInit(raw);
    fire(keyTarget(), "keyup", init);
    setModifier(init.key, false);
    await task();
  }

  internal.send_keys = async function (element, keys) {
    if (element && typeof element.focus === "function") {
      element.focus();
    }
    for (const ch of keys) {
      const key = KEYS[ch] || ch;
      if (["Shift", "Control", "Alt", "Meta"].includes(key)) {
        // A modifier stays pressed for the keys after it (WebDriver Element Send Keys).
        await keyDown(ch);
        continue;
      }
      await keyDown(ch);
      await keyUp(ch);
    }
    for (const m of ["Shift", "Control", "Alt", "Meta"]) {
      const held = {Shift: state.shift, Control: state.ctrl, Alt: state.alt, Meta: state.meta}[m];
      if (held) {
        await keyUp({Shift: "", Control: "", Alt: "", Meta: ""}[m]);
      }
    }
  };

  // WebDriver Perform Actions (WebDriver §17.5), one tick at a time.
  internal.action_sequence = async function (sources) {
    const ticks = Math.max(0, ...sources.map(s => s.actions.length));
    const down = new Map();
    for (let i = 0; i < ticks; i++) {
      for (const source of sources) {
        const action = source.actions[i];
        if (!action) continue;
        const pointerType = (source.parameters && source.parameters.pointerType) || "mouse";
        switch (action.type) {
          case "pointerMove": {
            let target = state.target || document.body;
            if (action.origin && typeof action.origin === "object") {
              target = action.origin;
            } else if (action.origin !== "pointer") {
              target = document.elementFromPoint(action.x, action.y) || document.body;
            }
            state.target = target;
            fire(target, "pointermove", pointerInit(target, -1, state.buttons, pointerType, 0));
            await task();
            if (pointerType === "mouse") {
              fire(target, "mousemove", {bubbles: true, cancelable: true, composed: true,
                                         button: 0, buttons: state.buttons});
              await task();
            }
            break;
          }
          case "pointerDown": {
            const target = state.target || document.body;
            down.set(action.button, {target, mouse: await pointerDown(target, action.button, pointerType)});
            break;
          }
          case "pointerUp": {
            const target = state.target || document.body;
            const was = down.get(action.button) || {target: null, mouse: true};
            down.delete(action.button);
            await pointerUp(target, action.button, pointerType, was.target, was.mouse);
            break;
          }
          case "keyDown":
            await keyDown(action.value);
            break;
          case "keyUp":
            await keyUp(action.value);
            break;
          case "pause":
            if (action.duration) {
              await new Promise(resolve => setTimeout(resolve, action.duration));
            }
            break;
        }
      }
    }
  };
})();
