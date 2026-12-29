// Reads the page once: its address and title, what each parser's selectors find, and the
// images and videos it shows. An expression: its value is the answer (`PageCapture::read`).
// It only reads: what the values mean is worked out in Rust (`parsers.rs`).
(function (parsers) {
  var TEXT = 20000, FOUND = 500;
  function text(value) {
    return value === undefined || value === null || value === '' ? null : String(value).slice(0, TEXT);
  }
  // A `data-` attribute of that name first: where pages keep the link of an image not loaded yet.
  function value(element, property) {
    var data = element.dataset && element.dataset[property];
    return text(data || element[property]);
  }
  function elements(selector) {
    if (selector.method === 'xpath') {
      var first = document.evaluate(selector.selector, document, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null);
      return [first.singleNodeValue];
    }
    return selector.all
      ? Array.prototype.slice.call(document.querySelectorAll(selector.selector), 0, FOUND)
      : [document.querySelector(selector.selector)];
  }
  // A selector that isn't one is told so: the others still find theirs.
  function values(selector) {
    try {
      return elements(selector)
        .map(function (element) { return element && value(element, selector.property); })
        .filter(function (found) { return found !== null; });
    } catch (error) {
      return null;
    }
  }
  function web(url) { return /^https?:/i.test(url || ''); }
  // What it covers of the page, zoomed or not: 0 when hidden. Not when transparent: some
  // sites (X) lay a clear image over the same one drawn as a background.
  function shown(element) {
    if (getComputedStyle(element).visibility !== 'visible') return 0;
    var box = element.getBoundingClientRect();
    return Math.round(box.width * box.height);
  }
  var answer = { url: location.href, title: document.title, values: {}, medias: [], players: [] };
  parsers.forEach(function (parser) {
    var fields = answer.values[parser.id] = {};
    Object.keys(parser.fields).forEach(function (field) {
      fields[field] = parser.fields[field].map(values);
    });
  });
  Array.prototype.forEach.call(document.images, function (image) {
    var url = image.currentSrc || image.src;
    if (!web(url) || !image.naturalWidth || answer.medias.length >= FOUND) return;
    answer.medias.push({
      url: url, tag: 'image', width: image.naturalWidth, height: image.naturalHeight, shown: shown(image)
    });
  });
  Array.prototype.slice.call(document.getElementsByTagName('video'), 0, FOUND).forEach(function (video) {
    var source = video.querySelector('source[src]');
    var url = [video.currentSrc, video.src, source && source.src].filter(web)[0];
    // One fed by a script (a stream's player) has no link: Rust finds which stream it plays.
    (url ? answer.medias : answer.players).push({
      url: url || '', tag: 'video', width: video.videoWidth, height: video.videoHeight,
      poster: web(video.poster) ? video.poster : null, shown: shown(video),
      playing: !video.paused && !video.ended
    });
  });
  return answer;
})(__PARSERS__)
