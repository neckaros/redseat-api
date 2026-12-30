(function () {
  'use strict';
  if (window.__redseatLinks) return;
  window.__redseatLinks = true;
  var key = '__TAB_KEY__';
  var host = (window.chrome && window.chrome.webview)
    || (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.ipc);
  var post = host && host.postMessage.bind(host);
  var later = window.setTimeout.bind(window);
  var tabs = !!key && !!post && window === window.top;
  var apply = Reflect.apply;
  var pathOf = Event.prototype.composedPath;
  var prevent = Event.prototype.preventDefault;
  var listen = EventTarget.prototype.addEventListener;
  var forget = EventTarget.prototype.removeEventListener;
  var hrefOf = Object.getOwnPropertyDescriptor(HTMLAnchorElement.prototype, 'href').get;
  // The address of a link of the web, or nothing.
  function address(a) {
    try {
      var href = apply(hrefOf, a, []);
      return /^https?:/i.test(href) ? href : null;
    } catch (e) { return null; }
  }
  function link(event) {
    if (!event.isTrusted || event.defaultPrevented) return null;
    var path = apply(pathOf, event, []);
    for (var i = 0; i < path.length; i++) {
      var node = path[i];
      if (node && node.tagName === 'A' && node.href) {
        return address(node) && !node.hasAttribute('download') ? node : null;
      }
    }
    return null;
  }
  // A frame of that name anywhere in the page, nested ones too (a few levels down).
  function hasFrame(name, w, depth) {
    w = w || window.top;
    depth = depth || 0;
    // The name may also be one of the window's own (`external`), or an element's id.
    var named = null;
    try { named = w[name]; } catch (e) {}
    var count = 0;
    try { count = w.length; } catch (e) {}
    for (var at = 0; named && at < count; at++) if (w[at] === named) return true;
    if (depth >= 4) return false;
    for (var i = 0; i < count; i++) {
      try { if (hasFrame(name, w[i], depth + 1)) return true; } catch (e) {}
    }
    return false;
  }
  function opensWindow(a) {
    var base = document.querySelector('base[target]');
    var target = a.target || (base && base.target) || '';
    var keyword = target.toLowerCase();
    if (!keyword || keyword === '_self' || keyword === '_parent' || keyword === '_top') return false;
    return keyword === '_blank' || !hasFrame(target);
  }
  function open(href, front) {
    if (tabs) {
      post('tab:' + key + (front ? ':front:' : ':back:') + href);
      return;
    }
    try { window.top.location.href = href; } catch (e) { window.location.href = href; }
  }
  // The last click on a link, and whether what it does by itself was stopped for it to
  // open here.
  var last = null;
  function clicked(event) {
    var a = link(event);
    if (!a) return;
    var asked = event.button === 1 || event.ctrlKey || event.shiftKey || event.metaKey;
    var click = last = { event: event, a: a, asked: asked, taken: false };
    // Added again, it comes after the page's own on the window: any of them may cancel.
    apply(forget, window, [event.type, passed]);
    apply(listen, window, [event.type, passed]);
    // Once the page had it, also when it stopped the event on its way.
    later(function () {
      if (!click.taken && (event.defaultPrevented || !(asked || opensWindow(a)))) return;
      var href = address(a);
      if (href) open(href, !asked || event.shiftKey);
    }, 0);
  }
  document.addEventListener('click', function (event) {
    if (event.button === 0) clicked(event);
  }, true);
  document.addEventListener('auxclick', function (event) {
    if (event.button === 1) clicked(event);
  }, true);
  // WKWebView would open a Cmd-clicked link in the page too.
  function passed(event) {
    if (!last || last.event !== event || event.defaultPrevented) return;
    if (!last.asked && !opensWindow(last.a)) return;
    last.taken = true;
    apply(prevent, event, []);
  }
})();
