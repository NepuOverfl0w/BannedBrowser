// The WPT runner's testdriver vendor file (it replaces resources/testdriver-vendor.js).
//
// WebDriver input, emulated with `__bbTestDriver(target, type, init)`, which dispatches a
// trusted event as real input would (bb-webapi installs it only for test runners). Each
// event goes out in a task of its own, as a browser's input events do.
//
// What pointers do goes through the code that the browser's own pages use (bb-webapi's `pointer.rs`):
// `:pointer` events. A click goes to the element it names, with no hit testing and no scrolling into
// view; other pointer actions do hit test. This runner has no text editing (that lives in
// bb-engine). Keys send key events:
// they don't type into text controls; an uncanceled Tab (or Shift+Tab) moves focus;
// Space on a button or summary and Enter on one or a link do click it (HTML's activation by key).
// `:hover` and `:active` match what the mouse is over and presses, and what Space is held on (as
// bb-engine's pages do it).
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
  const state = {shift: false, ctrl: false, alt: false, meta: false, spaceDown: null, keysTo: null,
                 pointers: new Map(), nextId: 2};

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

  // The input state of a pointer (the mouse, a finger or a pen), kept between action sequences.
  function pointer(type, name) {
    const key = type === "mouse" ? type : type + ":" + name;
    if (!state.pointers.has(key)) {
      const id = type === "mouse" ? 1 : state.nextId++;
      state.pointers.set(key, {pointerType: type, pointerId: id, isPrimary: true, down: 0,
                               clientX: 0, clientY: 0, view: document, on: null, force: false});
    }
    return state.pointers.get(key);
  }

  // The pointer does something: "move", "down" or "up". Resolves when the page has heard of it.
  async function point(p, what, button = 0) {
    if (p.pointerType === "touch" && what === "down") {
      // Each touch is a pointer of its own.
      p.pointerId = state.nextId++;
      p.isPrimary = ![...state.pointers.values()].some(q => q !== p && q.pointerType === "touch" && q.down);
    }
    p.down = Math.max(0, p.down + ({down: 1, up: -1}[what] || 0));
    await new Promise(done => dispatch(window, ":pointer", {...p, ...modifiers(), what, button, done}));
    await task();
  }

  // One command at a time, as WebDriver has it. Browsers handle the input of pointers before they
  // render, so such a command ends after that.
  let last = Promise.resolve();
  const rendered = () => new Promise(resolve => {
    requestAnimationFrame(() => setTimeout(resolve, 0));
    setTimeout(resolve, 50);
  });
  function serial(command, renders = true) {
    const result = last.then(command).then(renders ? rendered : () => {});
    last = result.catch(() => {});
    return result;
  }

  // WebDriver Element Click (§12.4.1) moves the pointer to the element first.
  async function click(element, button) {
    const p = pointer("mouse");
    Object.assign(p, middle(element), {view: element.ownerDocument, on: element, force: true});
    await point(p, "move");
    await point(p, "down", button);
    await point(p, "up", button);
    p.force = false;
  }

  internal.click = function (element) {
    return serial(() => click(element, 0));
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
    dispatch(window, ":pointer", {what: "keys", ...modifiers()});
  }

  // The elements a key activates (HTML §6.6.3 activation behavior by keyboard): Space
  // on buttons, summaries and check boxes when it's released, Enter on buttons, summaries and links.
  function activatedBy(target, key) {
    if (!target || target.nodeType !== 1 || target.namespaceURI !== "http://www.w3.org/1999/xhtml") {
      return false;
    }
    if (target.matches(":disabled")) {
      return false;
    }
    const name = target.localName;
    const type = name === "input" ? (target.type || "").toLowerCase() : "";
    const button = name === "button" || ["button", "submit", "reset", "image"].includes(type)
      || (name === "summary" && target.parentElement && target.parentElement.localName === "details"
          && target.parentElement.querySelector(":scope > summary") === target);
    if (key === " ") {
      return button || ["checkbox", "radio"].includes(type);
    }
    return key === "Enter" && (button || ((name === "a" || name === "area") && target.hasAttribute("href")));
  }

  function keyClick(target) {
    fire(target, "click", {bubbles: true, cancelable: true, composed: true, button: 0, buttons: 0,
                           detail: 0, pointerId: -1, pointerType: ""});
  }

  async function keyDown(raw) {
    const init = keyInit(raw);
    setModifier(init.key, true);
    const target = keyTarget();
    const go = fire(target, "keydown", init);
    if (go && init.key === "Tab") {
      dispatch(window, ":pointer", {what: "tab", ...modifiers()}); // As bb-engine does it.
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
      if (go && activatedBy(target, " ")) {
        dispatch(target.ownerDocument.defaultView || window, ":pointer", {what: "space", on: target, ...modifiers()});
      }
    }
    // UI Events §5.6.2 (legacy keypress): keys that produce a character, and Enter.
    // (Shortcuts don't.)
    if (go && !state.ctrl && !state.meta && (init.key.length === 1 || init.key === "Enter")) {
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
    setModifier(init.key, false);
    const go = fire(target, "keyup", init);
    await task();
    if (init.key === " ") {
      const down = state.spaceDown;
      state.spaceDown = null;
      if (down && down.nodeType === 1) {
        dispatch(down.ownerDocument.defaultView || window, ":pointer", {what: "space", ...modifiers()});
      }
      if (go && down === target && activatedBy(target, " ")) {
        keyClick(target);
        await task();
      }
    }
  }

  internal.send_keys = (element, keys) => serial(async () => {
    if (element && typeof element.focus === "function") {
      element.focus();
    }
    state.keysTo = element;
    try {
      await sendKeys(keys);
    } finally {
      state.keysTo = null;
    }
  }, false);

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
  internal.action_sequence = sources => serial(async () => {
    const ticks = Math.max(0, ...sources.map(s => s.actions.length));
    let turned = false;
    for (let i = 0; i < ticks; i++) {
      const pauses = []; // The tick takes as long as they do.
      for (const source of sources) {
        const action = source.actions[i];
        if (!action) continue;
        const type = (source.parameters && source.parameters.pointerType) || "mouse";
        const p = source.type === "pointer" ? pointer(type, source.id) : null;
        switch (action.type) {
          case "pointerMove": {
            if (action.origin && typeof action.origin === "object") {
              const on = action.origin;
              Object.assign(p, middle(on, action.x, action.y), {view: on.ownerDocument, on});
            } else if (action.origin === "pointer") {
              Object.assign(p, {clientX: p.clientX + action.x, clientY: p.clientY + action.y, on: null});
            } else {
              Object.assign(p, {clientX: action.x, clientY: action.y, view: document, on: null});
            }
            if (type === "touch" && p.down) {
              const target = p.view.elementFromPoint(p.clientX, p.clientY) || p.on;
              if (target && scroller(target, n => Object.values(room).some(test => test(n)))) {
                throw new Error("panning by touch is not supported");
              }
            }
            await point(p, "move", -1);
            break;
          }
          case "pointerDown":
            await point(p, "down", action.button);
            break;
          case "pointerUp":
            await point(p, "up", action.button);
            break;
          case "scroll": {
            // Where in the viewport: the mouse, which may be elsewhere, has no part in this.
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
              pauses.push(new Promise(resolve => setTimeout(resolve, action.duration)));
            }
            break;
        }
      }
      await Promise.all(pauses);
    }
  }, sources.some(source => source.type === "pointer"));
})();
