// The WPT runner's testdriver vendor file (it replaces resources/testdriver-vendor.js).
//
// WebDriver input, emulated with `__bbTestDriver(target, type, init)`, which dispatches a
// trusted event as real input would (bb-webapi installs it only for test runners). Each
// event goes out in a task of its own, as a browser's input events do.
//
// A click goes to the element it names, with no hit testing and no scrolling into view; the
// pointer's moves by coordinates do hit test. This runner has no text editing (that lives in
// bb-engine). Keys send key events:
// they don't type into text controls; an uncanceled Tab (or Shift+Tab) moves focus;
// Space on a button and Enter on a link or button do click it (HTML's activation by key).
// `:hover` and `:active` match what the mouse is over and presses (as bb-engine's pages do it; a
// held Space key makes nothing `:active` there yet).
// The browser doesn't pan by touch yet, and its keys scroll what is under the pointer rather than
// the box that has the focus: input that should do so is rejected, and its test fails instead of
// waiting for the scrolling until it times out.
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
  const state = {buttons: 0, target: null, shift: false, ctrl: false, alt: false, meta: false,
                 lastClick: null, spaceDown: null, keysTo: null,
                 down: new Map(), at: {clientX: 0, clientY: 0}};

  function modifiers() {
    return {shiftKey: state.shift, ctrlKey: state.ctrl, altKey: state.alt, metaKey: state.meta};
  }

  function fire(target, type, init) {
    return dispatch(target, type, Object.assign({view: window}, modifiers(), init));
  }

  // Where a point `x`, `y` off the middle of an element (of the part of it in the viewport, if
  // any is: WebDriver's "in-view center point") is in the viewport.
  function middle(element, x = 0, y = 0) {
    const r = element.getBoundingClientRect();
    const view = element.ownerDocument.defaultView || window;
    const of = (from, to, end) => {
      const [a, b] = [Math.max(0, from), Math.min(end, to)];
      return a < b ? (a + b) / 2 : (from + to) / 2;
    };
    return {clientX: of(r.left, r.right, view.innerWidth) + x,
            clientY: of(r.top, r.bottom, view.innerHeight) + y};
  }

  // The innermost box, other than the viewport, that `target` is in and `test` holds for.
  function scroller(target, test) {
    for (let n = target; n && n.nodeType === 1; n = n.parentElement || (n.getRootNode() || {}).host) {
      const d = n.ownerDocument;
      if (n === d.documentElement || n === d.body) {
        break;
      }
      const style = d.defaultView && d.defaultView.getComputedStyle(n);
      const scrolls = how => how === "auto" || how === "scroll";
      if (style && (scrolls(style.overflowX) || scrolls(style.overflowY)) && test(n)) {
        return n;
      }
    }
    return null;
  }

  const room = {
    up: n => n.scrollTop > 0,
    down: n => n.scrollTop < n.scrollHeight - n.clientHeight,
    left: n => n.scrollLeft > 0,
    right: n => n.scrollLeft < n.scrollWidth - n.clientWidth,
  };
  const SCROLL_KEYS = {
    ArrowUp: room.up, ArrowDown: room.down, ArrowLeft: room.left, ArrowRight: room.right,
    PageUp: room.up, PageDown: room.down, Home: room.up, End: room.down,
  };

  function pointerInit(target, button, buttons, pointerType, detail) {
    return {
      ...state.at,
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
    if (button === 0) {
      dispatch(target, ":active", {});
    }
    // A press elsewhere starts a new click count.
    if (state.lastClick && state.lastClick.target !== target) {
      state.lastClick = null;
    }
    state.buttons |= BUTTON_MASK[button] || 0;
    const mouse = fire(target, "pointerdown", pointerInit(target, button, state.buttons, pointerType, 0));
    await task();
    if (pointerType === "mouse" && mouse) {
      const init = {...state.at, bubbles: true, cancelable: true, composed: true, button,
                    buttons: state.buttons, detail: 1};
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

  // UI Events §4.3.3 and Pointer Events §4.1.3: the boundary events when the pointer moves
  // from one element to another: out and leave at the old one and its ancestors the new
  // one isn't in, then over and enter at the new one and those ancestors.
  function ancestors(n) {
    const out = [];
    for (; n; n = n.parentNode || n.host) {
      if (n.nodeType === 1) {
        out.push(n);
      }
    }
    return out;
  }

  async function boundary(from, to, pointerType) {
    if (from === to) {
      return;
    }
    const mouse = pointerType === "mouse";
    const fromChain = from ? ancestors(from) : [];
    const toChain = to ? ancestors(to) : [];
    const init = related => Object.assign(pointerInit(to, -1, state.buttons, pointerType, 0),
                                          {relatedTarget: related});
    const plain = (related, bubbles) => ({...state.at, bubbles, cancelable: bubbles, composed: bubbles,
                                          button: 0, buttons: state.buttons, relatedTarget: related});
    const go = async (target, type, init) => {
      fire(target, type, init);
      await task();
    };
    if (from && from.isConnected) {
      await go(from, "pointerout", init(to));
      if (mouse) await go(from, "mouseout", plain(to, true));
      for (const n of fromChain.filter(n => !toChain.includes(n))) {
        await go(n, "pointerleave", Object.assign(init(to), {bubbles: false, cancelable: false}));
        if (mouse) await go(n, "mouseleave", plain(to, false));
      }
    }
    if (to) {
      await go(to, "pointerover", init(from));
      if (mouse) await go(to, "mouseover", plain(from, true));
      for (const n of toChain.filter(n => !fromChain.includes(n)).reverse()) {
        await go(n, "pointerenter", Object.assign(init(from), {bubbles: false, cancelable: false}));
        if (mouse) await go(n, "mouseenter", plain(from, false));
      }
    }
  }

  async function pointerUp(target, button, pointerType, downTarget, mouse) {
    state.buttons &= ~(BUTTON_MASK[button] || 0);
    if (button === 0) {
      dispatch(window, ":active", {});
    }
    fire(target, "pointerup", pointerInit(target, button, state.buttons, pointerType, 0));
    await task();
    const init = {...state.at, bubbles: true, cancelable: true, composed: true, button,
                    buttons: state.buttons, detail: 1};
    if (pointerType === "mouse" && mouse) {
      fire(target, "mouseup", init);
      await task();
    }
    if (target === downTarget) {
      // UI Events §4.3.3.4: a second click on the same element soon after is a double click.
      const now = performance.now();
      const last = state.lastClick;
      const count = last && last.target === target && last.button === button && now - last.time < 500
        ? last.count + 1 : 1;
      state.lastClick = {target, button, time: now, count};
      fire(target, button === 0 ? "click" : "auxclick", Object.assign({}, init, {detail: count}));
      await task();
      if (button === 0 && count === 2) {
        fire(target, "dblclick", Object.assign({}, init, {detail: 2}));
        await task();
      }
    }
  }

  // WebDriver Element Click (§12.4.1) moves the pointer to the element first.
  async function click(element, button) {
    state.at = middle(element);
    dispatch(element, ":hover", state.at);
    await boundary(state.target, element, "mouse");
    state.target = element;
    const mouse = await pointerDown(element, button, "mouse");
    await pointerUp(element, button, "mouse", element, mouse);
  }

  internal.click = function (element) {
    return click(element, 0);
  };

  // testdriver.js checks that the element is in view; see above.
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

  // The elements a key activates (HTML §6.6.3 activation behavior by keyboard): Space
  // on buttons and check boxes when it's released, Enter on buttons and links.
  function activatedBy(target, key) {
    if (!target || target.nodeType !== 1 || target.namespaceURI !== "http://www.w3.org/1999/xhtml") {
      return false;
    }
    const name = target.localName;
    const type = name === "input" ? (target.type || "").toLowerCase() : "";
    const button = name === "button" || ["button", "submit", "reset", "image"].includes(type);
    if (key === " ") {
      return button || ["checkbox", "radio"].includes(type);
    }
    return key === "Enter" && (button || ((name === "a" || name === "area") && target.hasAttribute("href")));
  }

  function keyClick(target) {
    fire(target, "click", {bubbles: true, cancelable: true, composed: true, button: 0, buttons: 0,
                           detail: 0});
  }

  async function keyDown(raw) {
    const init = keyInit(raw);
    setModifier(init.key, true);
    const target = keyTarget();
    const go = fire(target, "keydown", init);
    if (go && init.key === "Tab") {
      dispatch(window, ":active", {}); // As bb-engine does it.
    }
    await task();
    // (Chromium and Gecko focus the scrolling box itself.)
    const from = state.keysTo || target;
    if (go && SCROLL_KEYS[init.key] && !from.matches("input, textarea, select")
        && scroller(from, SCROLL_KEYS[init.key])) {
      throw new Error("scrolling the focused box with keys is not supported");
    }
    if (init.key === " ") {
      state.spaceDown = go ? target : null;
    }
    // UI Events §5.6.2 (legacy keypress): keys that produce a character, and Enter.
    if (go && (init.key.length === 1 || init.key === "Enter")) {
      const charCode = init.key === "Enter" ? 13 : init.key.charCodeAt(0);
      const press = fire(target, "keypress", Object.assign({}, init, {charCode}));
      await task();
      if (press && activatedBy(target, init.key) && init.key === "Enter") {
        keyClick(target);
        await task();
      }
    }
  }

  async function keyUp(raw) {
    const init = keyInit(raw);
    const target = keyTarget();
    const go = fire(target, "keyup", init);
    setModifier(init.key, false);
    await task();
    if (init.key === " ") {
      const down = state.spaceDown;
      state.spaceDown = null;
      if (go && down === target && activatedBy(target, " ")) {
        keyClick(target);
        await task();
      }
    }
  }

  internal.send_keys = async function (element, keys) {
    if (element && typeof element.focus === "function") {
      element.focus();
    }
    state.keysTo = element;
    try {
      await sendKeys(keys);
    } finally {
      state.keysTo = null;
    }
  };

  async function sendKeys(keys) {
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
  }

  // WebDriver Perform Actions (WebDriver §17.5), one tick at a time. The pressed buttons
  // are the session's input state, kept between action sequences.
  internal.action_sequence = async function (sources) {
    const ticks = Math.max(0, ...sources.map(s => s.actions.length));
    let turned = false;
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
              state.at = middle(target, action.x, action.y);
            } else if (action.origin === "pointer") {
              state.at = {clientX: state.at.clientX + action.x, clientY: state.at.clientY + action.y};
            } else {
              state.at = {clientX: action.x, clientY: action.y};
              target = document.elementFromPoint(action.x, action.y) || document.body;
            }
            if (pointerType === "mouse") {
              dispatch(target, ":hover", state.at);
            }
            await boundary(state.target, target, pointerType);
            state.target = target;
            fire(target, "pointermove", pointerInit(target, -1, state.buttons, pointerType, 0));
            await task();
            if (pointerType === "touch" && state.down.size
                && scroller(target, n => Object.values(room).some(test => test(n)))) {
              throw new Error("panning by touch is not supported");
            }
            if (pointerType === "mouse") {
              fire(target, "mousemove", {...state.at, bubbles: true, cancelable: true, composed: true,
                                         button: 0, buttons: state.buttons});
              await task();
            }
            break;
          }
          case "pointerDown": {
            const target = state.target || document.body;
            state.down.set(action.button, {target, mouse: await pointerDown(target, action.button, pointerType)});
            break;
          }
          case "pointerUp": {
            const target = state.target || document.body;
            const was = state.down.get(action.button) || {target: null, mouse: true};
            state.down.delete(action.button);
            await pointerUp(target, action.button, pointerType, was.target, was.mouse);
            break;
          }
          case "scroll": {
            // Where in the viewport: `state.at` is the mouse's, which has no part in this.
            let at = {clientX: action.x, clientY: action.y}, view = window;
            if (action.origin && typeof action.origin === "object") {
              at = middle(action.origin, action.x, action.y);
              view = action.origin.ownerDocument.defaultView || window;
            }
            dispatch(view, "wheel", {...at, ...modifiers(), deltaX: action.deltaX, deltaY: action.deltaY,
                                       first: !turned});
            turned = true;
            await task();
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
