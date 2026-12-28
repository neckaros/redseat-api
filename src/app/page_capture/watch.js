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

  // What scripts ask for: playlists, the files of players. Their answers say their type.
  var fetched = window.fetch;
  if (fetched) {
    window.fetch = function () {
      return fetched.apply(this, arguments).then(function (response) {
        try {
          tell({
            url: response.url, status: response.status,
            type: response.headers.get('content-type'),
            size: number(response.headers.get('content-length'))
          });
        } catch (error) {}
        return response;
      });
    };
  }
  var send = XMLHttpRequest.prototype.send;
  XMLHttpRequest.prototype.send = function () {
    this.addEventListener('load', function () {
      try {
        tell({
          url: this.responseURL, status: this.status,
          type: this.getResponseHeader('content-type'),
          size: number(this.getResponseHeader('content-length'))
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
        tell({ url: entry.name, size: entry.encodedBodySize || null });
      });
    }).observe({ type: 'resource', buffered: true });
  } catch (error) {}
})();
