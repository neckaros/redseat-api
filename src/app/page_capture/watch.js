// Tells the app the medias a page loads, for a web view that doesn't show its requests
// (WKWebView, a phone's). Added at the start of every document, frames included: players
// are often in one. It posts JSON texts, read by `PageCapture::message`.
(function () {
  if (window.__redseatWatch) return;
  window.__redseatWatch = true;
  var stringify = JSON.stringify;
  function tell(media) {
    if (!/^https?:/i.test(media.url || '')) return;
    media.redseat = 'media';
    media.document = location.href;
    try { __POST__(stringify(media)); } catch (error) {}
  }
  function number(text) { return /^\d+$/.test(text || '') ? parseInt(text, 10) : null; }
  // The whole file's size. Of a part (206), its length says nothing, and another site's
  // range may be hidden from the page: then unknown.
  function whole(status, header) {
    if (status === 200) return number(header('content-length'));
    return status !== 206 ? null : number((header('content-range') || '').split('/').pop().trim());
  }

  // What scripts ask for: playlists, the files of players. Their answers say their type.
  var fetched = window.fetch;
  if (fetched) {
    window.fetch = function () {
      return fetched.apply(this, arguments).then(function (response) {
        try {
          tell({
            url: response.url, status: response.status,
            type: response.headers.get('content-type'),
            size: whole(response.status, function (name) { return response.headers.get(name); })
          });
        } catch (error) {}
        return response;
      });
    };
  }
  var send = XMLHttpRequest.prototype.send, heard = new WeakSet();
  XMLHttpRequest.prototype.send = function () {
    // Once each: a page may send the same one again.
    if (!heard.has(this)) heard.add(this), this.addEventListener('load', function () {
      var request = this;
      try {
        tell({
          url: this.responseURL, status: this.status,
          type: this.getResponseHeader('content-type'),
          size: whole(this.status, function (name) { return request.getResponseHeader(name); })
        });
      } catch (error) {}
    });
    return send.apply(this, arguments);
  };

  // What the page shows: these events don't bubble, but are seen on their way down.
  document.addEventListener('load', function (event) {
    var image = event.target;
    if (!image || image.tagName !== 'IMG') return;
    tell({
      url: image.currentSrc || image.src, tag: 'image',
      width: image.naturalWidth, height: image.naturalHeight
    });
  }, true);
  document.addEventListener('loadedmetadata', function (event) {
    var video = event.target;
    if (!video || video.tagName !== 'VIDEO') return;
    tell({
      url: video.currentSrc || video.src, tag: 'video',
      width: video.videoWidth, height: video.videoHeight, poster: video.poster || null
    });
  }, true);

  // The rest (backgrounds, images made by scripts), known by its extension only.
  try {
    new PerformanceObserver(function (list) {
      list.getEntries().forEach(function (entry) {
        // Not known everywhere, and 0 when another site hides it: then taken as loaded.
        var status = entry.responseStatus || null;
        // A size only when known to be the whole file's: a player asks for parts.
        var size = status === 200 ? entry.encodedBodySize : 0;
        tell({ url: entry.name, status: status, size: size || null });
      });
    }).observe({ type: 'resource', buffered: true });
  } catch (error) {}
})();
