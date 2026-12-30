// Tells the app the medias a page loads, for a web view that doesn't show its requests
// (WKWebView, a phone's). Added at the start of every document, frames included: players
// are often in one. It posts JSON texts, read by `PageCapture::message`.
(function () {
  if (window.__redseatWatch) return;
  window.__redseatWatch = true;
  var stringify = JSON.stringify;
  function post(text) { try { __POST__(text); } catch (error) {} }
  // A page shown again as it was left (Back) loads nothing: the medias it told are told
  // again, not all the rest a page loads.
  var told = new Map();
  var kept = /"(tag|playlist)":|"type":"(image|video|audio)\/|mpegurl|dash\+xml|\.(m3u8|mpd|mp4|m4v|webm|mkv|mov|avi|flv|jpe?g|png|webp|gif|avif|hei[cf]|bmp|tiff)\b/i;
  var other = /^\{"url":"[^"?#]*\.(ts|m4s|cmf[va]|js|css|json)["?#]/i;
  window.addEventListener('pageshow', function (event) {
    if (event.persisted) told.forEach(function (text) { post(text); });
  });
  function tell(media) {
    if (!/^https?:/i.test(media.url || '')) return;
    media.redseat = 'media';
    media.document = location.href;
    var text = stringify(media);
    if (kept.test(text) && !other.test(text)) {
      // As last told: a live stream's player asks for its playlist again and again.
      var key = [media.tag || '', media.playlist ? 'playlist' : '', media.url].join(' ');
      if (told.has(key) || told.size < 5000) told.set(key, text);
    }
    post(text);
  }
  function number(text) { return /^\d+$/.test(text || '') ? parseInt(text, 10) : null; }
  // The whole file's size. Of a part (206), its length says nothing, and another site's
  // range may be hidden from the page: then unknown.
  function whole(status, header) {
    if (status === 200) return number(header('content-length'));
    return status !== 206 ? null : number((header('content-range') || '').split('/').pop().trim());
  }

  // A playlist's text too: the main one lists the others of its video.
  function playlist(url, status, type, text) {
    if (text && text.length < 500000) tell({ url: url, status: status, type: type, playlist: text });
  }
  function listed(url, type) { return /mpegurl/i.test(type || '') || /\.m3u8([?#]|$)/i.test(url || ''); }

  // What scripts ask for: playlists, the files of players. Their answers say their type.
  var fetched = window.fetch;
  if (fetched) {
    window.fetch = function () {
      return fetched.apply(this, arguments).then(function (response) {
        try {
          var type = response.headers.get('content-type');
          tell({
            url: response.url, status: response.status, type: type,
            size: whole(response.status, function (name) { return response.headers.get(name); })
          });
          if (listed(response.url, type)) response.clone().text().then(function (text) {
            playlist(response.url, response.status, type, text);
          }, function () {});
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
        var type = this.getResponseHeader('content-type');
        tell({
          url: this.responseURL, status: this.status, type: type,
          size: whole(this.status, function (name) { return request.getResponseHeader(name); })
        });
        if (listed(this.responseURL, type)) {
          var text = this.responseType === 'arraybuffer'
            ? new TextDecoder().decode(this.response)
            : /^(text)?$/.test(this.responseType) ? this.responseText : null;
          playlist(this.responseURL, this.status, type, text);
        }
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
