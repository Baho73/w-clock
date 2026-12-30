(function () {
  'use strict';

  // W–Clock · Бумага — локальный браузерный прототип. Зависит только от window.Engine и window.Calendars.

  var MSK_OFFSET = 180;
  var MINUTES_PER_DAY = 1440;
  var MINUTES_PER_WEEK = 10080;
  var STORAGE_KEY = 'w-clock.schedule.browser-prototype.v1';
  var MAX_HISTORY = 60;

  var ZONE_NAMES = { UTC: 'UTC', 'Europe/Moscow': 'Европа/Москва', 'Asia/Shanghai': 'Азия/Шанхай' };
  var ZONE_OFFSETS = { UTC: 0, 'Europe/Moscow': 180, 'Asia/Shanghai': 480 };
  var ZONE_OFFSET_LABELS = { UTC: 'UTC+0', 'Europe/Moscow': 'UTC+3', 'Asia/Shanghai': 'UTC+8' };
  var ZONE_ABBR = { UTC: 'UTC', 'Europe/Moscow': 'МСК', 'Asia/Shanghai': 'UTC+8' };
  var COUNTRY_NAMES = { CN: 'Китай', RU: 'Россия', NONE: 'Без календаря' };
  var WEEKDAY_SHORT = ['Пн', 'Вт', 'Ср', 'Чт', 'Пт', 'Сб', 'Вс'];
  var WEEKDAY_FULL = ['Понедельник', 'Вторник', 'Среда', 'Четверг', 'Пятница', 'Суббота', 'Воскресенье'];
  var WEEKDAY_LOWER = ['понедельник', 'вторник', 'среда', 'четверг', 'пятница', 'суббота', 'воскресенье'];
  var WEEKDAY_UPPER = ['ПОНЕДЕЛЬНИК', 'ВТОРНИК', 'СРЕДА', 'ЧЕТВЕРГ', 'ПЯТНИЦА', 'СУББОТА', 'ВОСКРЕСЕНЬЕ'];
  var MONTH_GEN = ['января', 'февраля', 'марта', 'апреля', 'мая', 'июня', 'июля', 'августа', 'сентября', 'октября', 'ноября', 'декабря'];

  var DOM_IDS = [
    'btnDemo', 'btnBlank', 'btnImport', 'btnExport', 'importFile', 'nameInput', 'introMeta',
    'saveChip', 'saveText', 'fatalError', 'workspace', 'weekZoneNote', 'toolPaint', 'toolErase',
    'copySource', 'btnCopyWeekdays', 'btnUndo', 'btnRedo', 'weekScroll', 'weekGrid', 'weekTotal',
    'editDayTitle', 'dayTabs', 'dayEditor', 'specialMeta', 'specialTabs', 'specialEditor', 'specialHint',
    'countrySelect', 'timeZoneSelect', 'calendarYears', 'calendarSummary', 'calendarCounts',
    'useWorkdays', 'btnAddException', 'exceptionsList', 'dialWrap', 'modeBadge', 'momentHuman',
    'statusPill', 'statusText', 'untilText', 'previewReason', 'previewWarning', 'weekMinute',
    'ruleDateShort', 'previewDate', 'btnPrevHour', 'btnNow', 'btnNextHour', 'scrubber', 'scrubOut',
    'resolveDate', 'resolveReason', 'resolveWarning', 'colorInput', 'colorHex', 'enabledInput',
    'countdownInput', 'storageNote', 'exceptionDialog', 'exceptionForm', 'exceptionTitle',
    'btnExceptionClose', 'exceptionFrom', 'exceptionTo', 'exceptionIntervals', 'exceptionError',
    'btnExceptionCancel', 'toast'
  ];

  var state = {
    schedule: null,
    live: true,
    simMs: Date.now(),
    tool: 'paint',
    editDay: 0,
    specialTab: 'holiday',
    copySource: 0,
    undoStack: [],
    redoStack: [],
    gridFocus: { day: 0, hour: 9 },
    drag: null,
    touchKey: null,
    savedAt: null,
    saveOk: true,
    exceptionDraft: null,
    clockTimer: null,
    toastTimer: null,
    startupNotice: ''
  };
  var els = {};

  function cacheDom() {
    for (var i = 0; i < DOM_IDS.length; i += 1) els[DOM_IDS[i]] = document.getElementById(DOM_IDS[i]);
  }

  function clone(value) { return JSON.parse(JSON.stringify(value)); }

  function esc(value) {
    return String(value === null || value === undefined ? '' : value)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  function errorMessage(error) {
    if (error && error.message) return String(error.message);
    return String(error);
  }

  function pad2(n) { return n < 10 ? '0' + n : String(n); }

  function plural(n, one, few, many) {
    var n10 = n % 10;
    var n100 = n % 100;
    if (n10 === 1 && n100 !== 11) return one;
    if (n10 >= 2 && n10 <= 4 && (n100 < 12 || n100 > 14)) return few;
    return many;
  }

  function sumIntervals(intervals) {
    var total = 0;
    for (var i = 0; i < intervals.length; i += 1) total += intervals[i][1] - intervals[i][0];
    return total;
  }

  function mergeIntervals(list) {
    var sorted = [];
    var i;
    for (i = 0; i < list.length; i += 1) {
      var pair = list[i];
      if (!pair || pair.length !== 2) continue;
      if (!(pair[1] > pair[0])) continue;
      sorted.push([pair[0], pair[1]]);
    }
    sorted.sort(function (a, b) { return a[0] - b[0] || a[1] - b[1]; });
    var out = [];
    for (i = 0; i < sorted.length; i += 1) {
      var cur = sorted[i];
      if (!out.length || cur[0] > out[out.length - 1][1]) {
        out.push([cur[0], cur[1]]);
      } else if (cur[1] > out[out.length - 1][1]) {
        out[out.length - 1][1] = cur[1];
      }
    }
    return out;
  }

  function subtractRange(intervals, start, end) {
    var out = [];
    for (var i = 0; i < intervals.length; i += 1) {
      var a = intervals[i][0];
      var b = intervals[i][1];
      if (b <= start || a >= end) {
        out.push([a, b]);
      } else {
        if (a < start) out.push([a, start]);
        if (b > end) out.push([end, b]);
      }
    }
    return out;
  }

  function formatClock(minutes) {
    if (minutes === 1440) return '24:00';
    return pad2(Math.floor(minutes / 60)) + ':' + pad2(minutes % 60);
  }

  function parseClockValue(raw, allowEndOfDay) {
    if (typeof raw !== 'string') return null;
    var s = raw.trim();
    if (allowEndOfDay && (s === '24:00' || s === '24.00')) return 1440;
    var m = /^([0-9]{1,2})[:.]([0-9]{2})$/.exec(s);
    if (!m) return null;
    var h = Number(m[1]);
    var min = Number(m[2]);
    if (min < 0 || min > 59 || h < 0 || h > 23) return null;
    return h * 60 + min;
  }

  function normalizeRawIntervals(raw) {
    var sorted = raw.slice().sort(function (a, b) { return a[0] - b[0] || a[1] - b[1]; });
    for (var i = 1; i < sorted.length; i += 1) {
      if (sorted[i][0] < sorted[i - 1][1]) {
        return {
          ok: false,
          error: 'Интервалы пересекаются: ' + formatClock(sorted[i - 1][0]) + '–' + formatClock(sorted[i - 1][1]) + ' и ' + formatClock(sorted[i][0]) + '–' + formatClock(sorted[i][1]) + '.'
        };
      }
    }
    return { ok: true, intervals: mergeIntervals(sorted) };
  }

  function findFreeGap(intervals, preferred) {
    var cursor = 0;
    var firstSmall = null;
    for (var i = 0; i < intervals.length; i += 1) {
      if (intervals[i][0] > cursor) {
        var length = intervals[i][0] - cursor;
        if (length >= preferred) return [cursor, cursor + preferred];
        if (!firstSmall) firstSmall = [cursor, intervals[i][0]];
      }
      if (intervals[i][1] > cursor) cursor = intervals[i][1];
    }
    if (cursor < 1440) {
      var tail = 1440 - cursor;
      if (tail >= preferred) return [cursor, cursor + preferred];
      if (!firstSmall) firstSmall = [cursor, 1440];
    }
    return firstSmall;
  }

  function formatHoursMinutes(total) {
    var h = Math.floor(total / 60);
    var m = total % 60;
    return h + ' ч' + (m ? ' ' + m + ' мин' : '');
  }

  function formatDuration(minutes) {
    if (minutes === null || minutes === undefined) return '';
    if (minutes < 60) return minutes + ' мин';
    var days = Math.floor(minutes / 1440);
    var hours = Math.floor((minutes % 1440) / 60);
    var mins = minutes % 60;
    var parts = [];
    if (days) parts.push(days + ' ' + plural(days, 'день', 'дня', 'дней'));
    if (hours) parts.push(hours + ' ч');
    if (mins) parts.push(mins + ' мин');
    return parts.join(' ');
  }

  function formatIntervalsDisplay(intervals) {
    if (!intervals || !intervals.length) return 'Без окон';
    if (intervals.length === 1 && intervals[0][0] === 0 && intervals[0][1] === 1440) return 'Весь день';
    return intervals.map(function (pair) { return formatClock(pair[0]) + '–' + formatClock(pair[1]); }).join(', ');
  }

  function formatYears(years) {
    if (!years || !years.length) return 'нет лет данных';
    var sorted = years.slice().sort(function (a, b) { return a - b; });
    var parts = [];
    var start = sorted[0];
    var prev = sorted[0];
    for (var i = 1; i < sorted.length; i += 1) {
      if (sorted[i] === prev + 1) {
        prev = sorted[i];
      } else {
        parts.push(start === prev ? String(start) : start + '–' + prev);
        start = sorted[i];
        prev = sorted[i];
      }
    }
    parts.push(start === prev ? String(start) : start + '–' + prev);
    return parts.join(', ');
  }

  function partsAtOffset(ms, offsetMinutes) {
    var d = new Date(ms + offsetMinutes * 60000);
    return {
      year: d.getUTCFullYear(),
      month: d.getUTCMonth() + 1,
      day: d.getUTCDate(),
      weekday: (d.getUTCDay() + 6) % 7,
      hour: d.getUTCHours(),
      minute: d.getUTCMinutes(),
      second: d.getUTCSeconds()
    };
  }

  function mskParts(ms) { return partsAtOffset(ms, MSK_OFFSET); }
  function zonedParts(ms, zone) { return partsAtOffset(ms, ZONE_OFFSETS[zone] || 0); }

  function isoDateAt(ms, zone) {
    var p = zonedParts(ms, zone);
    return p.year + '-' + pad2(p.month) + '-' + pad2(p.day);
  }

  function mskClockText(ms) {
    var p = mskParts(ms);
    return pad2(p.hour) + ':' + pad2(p.minute);
  }

  function mskMomentText(ms) {
    var p = mskParts(ms);
    return WEEKDAY_LOWER[p.weekday] + ', ' + p.day + ' ' + MONTH_GEN[p.month - 1] + ' ' + p.year + ' · ' + pad2(p.hour) + ':' + pad2(p.minute) + ' МСК';
  }

  function mskInputValue(ms) {
    var p = mskParts(ms);
    return p.year + '-' + pad2(p.month) + '-' + pad2(p.day) + 'T' + pad2(p.hour) + ':' + pad2(p.minute);
  }

  function parseMskInput(value) {
    var m = /^([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2})(?::([0-9]{2}))?$/.exec(value || '');
    if (!m) return null;
    var y = Number(m[1]);
    var mo = Number(m[2]);
    var da = Number(m[3]);
    var hh = Number(m[4]);
    var mi = Number(m[5]);
    var ss = Number(m[6] || 0);
    var utc = Date.UTC(y, mo - 1, da, hh, mi, ss);
    var d = new Date(utc);
    if (d.getUTCFullYear() !== y || d.getUTCMonth() !== mo - 1 || d.getUTCDate() !== da || d.getUTCHours() !== hh || d.getUTCMinutes() !== mi) return null;
    return utc - MSK_OFFSET * 60000;
  }

  function parseIsoDateParts(iso) {
    var m = /^([0-9]{4})-([0-9]{2})-([0-9]{2})$/.exec(iso || '');
    if (!m) return null;
    var y = Number(m[1]);
    var mo = Number(m[2]);
    var da = Number(m[3]);
    var d = new Date(Date.UTC(y, mo - 1, da));
    if (d.getUTCFullYear() !== y || d.getUTCMonth() !== mo - 1 || d.getUTCDate() !== da) return null;
    return { year: y, month: mo, day: da, weekday: (d.getUTCDay() + 6) % 7 };
  }

  function isValidIsoDate(value) { return parseIsoDateParts(value) !== null; }

  function formatIsoDay(iso) {
    var p = parseIsoDateParts(iso);
    if (!p) return iso;
    return p.day + ' ' + MONTH_GEN[p.month - 1] + ' ' + p.year;
  }

  function formatIsoShort(iso) {
    var p = parseIsoDateParts(iso);
    if (!p) return iso;
    return pad2(p.day) + '.' + pad2(p.month) + '.' + p.year;
  }

  function formatIsoRangeHuman(from, to) {
    var a = parseIsoDateParts(from);
    var b = parseIsoDateParts(to);
    if (!a || !b) return from + ' — ' + to;
    if (from === to) return formatIsoDay(from);
    if (a.year === b.year && a.month === b.month) return a.day + '–' + b.day + ' ' + MONTH_GEN[a.month - 1] + ' ' + a.year;
    if (a.year === b.year) return a.day + ' ' + MONTH_GEN[a.month - 1] + ' — ' + b.day + ' ' + MONTH_GEN[b.month - 1] + ' ' + a.year;
    return formatIsoDay(from) + ' — ' + formatIsoDay(to);
  }

  function daysInclusive(from, to) {
    var a = parseIsoDateParts(from);
    var b = parseIsoDateParts(to);
    if (!a || !b) return 1;
    return Math.round((Date.UTC(b.year, b.month - 1, b.day) - Date.UTC(a.year, a.month - 1, a.day)) / 86400000) + 1;
  }

  function startOfMskWeek(ms) {
    var p = mskParts(ms);
    var mondayDateUtc = Date.UTC(p.year, p.month - 1, p.day) - p.weekday * 86400000;
    return mondayDateUtc - MSK_OFFSET * 60000;
  }

  function mskWeekMinute(ms) {
    var p = mskParts(ms);
    return p.weekday * 1440 + p.hour * 60 + p.minute;
  }

  function zoneDescription(zone) {
    return ZONE_NAMES[zone] + ' (' + ZONE_OFFSET_LABELS[zone] + ')';
  }


  function validateCandidate(obj) {
    try {
      window.Engine.validate(obj);
      return { ok: true, error: '' };
    } catch (err) {
      return { ok: false, error: errorMessage(err) };
    }
  }

  function showToast(message, kind, duration) {
    els.toast.textContent = message;
    els.toast.className = 'toast is-visible' + (kind === 'error' ? ' is-error' : kind === 'ok' ? ' is-ok' : '');
    if (state.toastTimer) clearTimeout(state.toastTimer);
    state.toastTimer = setTimeout(function () {
      els.toast.className = 'toast';
      state.toastTimer = null;
    }, duration || (kind === 'error' ? 7000 : 3400));
  }

  function saveLocal() {
    try {
      window.localStorage.setItem(STORAGE_KEY, JSON.stringify(state.schedule));
      state.savedAt = Date.now();
      state.saveOk = true;
    } catch (err) {
      state.savedAt = null;
      state.saveOk = false;
    }
    renderSaveState();
  }

  function renderSaveState() {
    if (!state.saveOk) {
      els.saveText.textContent = 'Локальное сохранение недоступно';
      els.storageNote.textContent = 'Браузер не разрешил локальное хранилище. Экспортируйте JSON, чтобы не потерять расписание.';
      els.storageNote.classList.add('is-error');
    } else {
      var suffix = state.savedAt ? ' · ' + mskClockText(state.savedAt) + ' МСК' : '';
      els.saveText.textContent = 'Сохранено локально' + suffix;
      els.storageNote.textContent = 'Изменения автоматически сохраняются в локальном хранилище этого браузера. Для другого устройства используйте экспорт.';
      els.storageNote.classList.remove('is-error');
    }
    els.saveChip.classList.toggle('is-error', !state.saveOk);
  }

  function commit(next, opts) {
    opts = opts || {};
    var before = JSON.stringify(state.schedule);
    var candidate;
    try {
      candidate = clone(next);
      window.Engine.validate(candidate);
    } catch (err) {
      showToast('Не удалось применить изменение: ' + errorMessage(err), 'error');
      renderAll();
      return false;
    }
    var after = JSON.stringify(candidate);
    if (after === before) {
      if (!opts.skipPrecision) renderAll();
      return true;
    }
    if (opts.record !== false) {
      state.undoStack.push(before);
      if (state.undoStack.length > MAX_HISTORY) state.undoStack.shift();
      state.redoStack = [];
    }
    state.schedule = candidate;
    if (opts.save !== false) saveLocal();
    if (opts.render !== false) {
      if (opts.skipPrecision) renderAfterPrecisionEdit(); else renderAll();
    }
    if (opts.toast) showToast(opts.toast, opts.toastKind || 'ok');
    return true;
  }

  function renderAfterPrecisionEdit() {
    renderWeek();
    renderCalendar();
    renderSettings();
    renderPreview();
    renderSaveState();
  }

  function undo() {
    if (!state.undoStack.length) return;
    var snapshot = state.undoStack.pop();
    try {
      var obj = JSON.parse(snapshot);
      window.Engine.validate(obj);
      state.redoStack.push(JSON.stringify(state.schedule));
      state.schedule = obj;
      saveLocal();
      renderAll();
      showToast('Изменение отменено.', 'ok');
    } catch (err) {
      showToast('Не удалось отменить изменение: ' + errorMessage(err), 'error');
      renderAll();
    }
  }

  function redo() {
    if (!state.redoStack.length) return;
    var snapshot = state.redoStack.pop();
    try {
      var obj = JSON.parse(snapshot);
      window.Engine.validate(obj);
      state.undoStack.push(JSON.stringify(state.schedule));
      state.schedule = obj;
      saveLocal();
      renderAll();
      showToast('Изменение повторено.', 'ok');
    } catch (err) {
      showToast('Не удалось повторить изменение: ' + errorMessage(err), 'error');
      renderAll();
    }
  }

  function makeBlankSchedule() {
    var base = window.Calendars && window.Calendars.NONE ? window.Calendars.NONE : { years: [], holidays: [], workdays: [] };
    return {
      type: 'w-clock.schedule',
      version: 1,
      name: 'Новое расписание',
      color: '#328260',
      enabled: true,
      countdown: true,
      timeZone: 'UTC',
      calendar: {
        country: 'NONE',
        years: base.years.slice(),
        holidays: base.holidays.slice(),
        workdays: base.workdays.slice(),
        useWorkdays: false
      },
      week: [[], [], [], [], [], [], []],
      holiday: [],
      workday: [],
      exceptions: []
    };
  }

  function loadSchedule(obj) {
    state.schedule = clone(obj);
    state.undoStack = [];
    state.redoStack = [];
    state.editDay = 0;
    state.specialTab = 'holiday';
    state.copySource = 0;
    state.tool = 'paint';
    state.gridFocus = { day: 0, hour: 9 };
    state.live = true;
    state.simMs = Date.now();
    state.drag = null;
    state.touchKey = null;
    state.exceptionDraft = null;
    if (els.exceptionDialog && els.exceptionDialog.open) els.exceptionDialog.close();
    saveLocal();
    renderAll();
    armClock();
  }

  function replaceWithTemplate(kind) {
    var candidate;
    try {
      candidate = kind === 'demo' ? clone(window.Engine.demo()) : makeBlankSchedule();
      window.Engine.validate(candidate);
    } catch (err) {
      showToast('Шаблон не прошёл проверку: ' + errorMessage(err), 'error');
      return;
    }
    if (JSON.stringify(candidate) === JSON.stringify(state.schedule)) {
      showToast(kind === 'demo' ? 'Демо-шаблон уже открыт.' : 'Пустое расписание уже открыто.', 'ok');
      return;
    }
    var question = kind === 'demo'
      ? 'Заменить текущее расписание шаблоном «DeepSeek −50%»? Текущие настройки будут потеряны.'
      : 'Создать новое пустое расписание вместо текущего? Текущие настройки будут потеряны.';
    if (!window.confirm(question)) return;
    loadSchedule(candidate);
    showToast(kind === 'demo' ? 'Открыт шаблон «DeepSeek −50%».' : 'Открыто новое пустое расписание.', 'ok');
  }

  function renderAll() {
    renderHeaderFields();
    renderWeek();
    renderPrecision();
    renderCalendar();
    renderSettings();
    renderPreview();
    renderSaveState();
  }

  function renderHeaderFields() {
    els.nameInput.value = state.schedule.name;
    document.title = state.schedule.name + ' · W–Clock Бумага';
    els.introMeta.textContent = 'Правила и сетка — ' + zoneDescription(state.schedule.timeZone) + '; предпросмотр — всегда МСК (UTC+3). Нарисуйте окна действия, затем уточните праздники и исключения.';
  }

  function renderSettings() {
    document.documentElement.style.setProperty('--schedule-color', state.schedule.color);
    els.colorInput.value = state.schedule.color.toLowerCase();
    els.colorHex.textContent = state.schedule.color.toLowerCase();
    els.enabledInput.checked = state.schedule.enabled;
    els.countdownInput.checked = state.schedule.countdown;
  }

  function hourCellInfo(intervals, hour) {
    var start = hour * 60;
    var end = start + 60;
    var parts = [];
    var total = 0;
    for (var i = 0; i < intervals.length; i += 1) {
      var lo = Math.max(start, intervals[i][0]);
      var hi = Math.min(end, intervals[i][1]);
      if (hi > lo) {
        parts.push({ left: (lo - start) * 100 / 60, width: (hi - lo) * 100 / 60 });
        total += hi - lo;
      }
    }
    return { parts: parts, total: total };
  }

  function cellFillSpans(parts) {
    var html = '';
    for (var i = 0; i < parts.length; i += 1) {
      html += '<span class="cell-fill" style="--fill-left:' + parts[i].left.toFixed(3) + '%;--fill-width:' + parts[i].width.toFixed(3) + '%"></span>';
    }
    return html;
  }

  function cellStateLabel(total) {
    if (total === 0) return 'свободно';
    if (total === 60) return 'занято полностью';
    return 'занято ' + total + ' мин';
  }

  function hourCellAria(day, hour, info) {
    return WEEKDAY_FULL[day] + ', ' + formatClock(hour * 60) + '–' + formatClock((hour + 1) * 60) + ' — ' + cellStateLabel(info.total) + '.';
  }

  function hourCellTitle(day, hour, intervals) {
    var info = hourCellInfo(intervals, hour);
    return WEEKDAY_SHORT[day] + ' · ' + formatClock(hour * 60) + '–' + formatClock((hour + 1) * 60) + ' — ' + cellStateLabel(info.total);
  }

  function hourCellHtml(day, hour, intervals) {
    var info = hourCellInfo(intervals, hour);
    var cls = 'hour-cell' + (info.total === 60 ? ' is-full' : info.total > 0 ? ' is-partial' : '');
    var tab = state.gridFocus.day === day && state.gridFocus.hour === hour ? '0' : '-1';
    return '<button type="button" class="' + cls + '" data-day="' + day + '" data-hour="' + hour + '" tabindex="' + tab + '" aria-label="' + esc(hourCellAria(day, hour, info)) + '" title="' + esc(hourCellTitle(day, hour, intervals)) + '">' + cellFillSpans(info.parts) + '</button>';
  }

  function updateHourCellDom(btn, day, hour, intervals) {
    if (!btn) return;
    var info = hourCellInfo(intervals, hour);
    btn.className = 'hour-cell' + (info.total === 60 ? ' is-full' : info.total > 0 ? ' is-partial' : '');
    btn.innerHTML = cellFillSpans(info.parts);
    btn.setAttribute('aria-label', hourCellAria(day, hour, info));
    btn.setAttribute('title', hourCellTitle(day, hour, intervals));
  }

  function syncToolButtons() {
    var paint = state.tool === 'paint';
    els.toolPaint.classList.toggle('is-active', paint);
    els.toolPaint.setAttribute('aria-pressed', paint ? 'true' : 'false');
    els.toolErase.classList.toggle('is-active', !paint);
    els.toolErase.setAttribute('aria-pressed', paint ? 'false' : 'true');
  }

  function weekGridLabel() {
    return 'Активные часы, ' + zoneDescription(state.schedule.timeZone) + '. Инструмент: ' + (state.tool === 'paint' ? 'рисовать' : 'стирать') + '. Стрелки — переход по ячейкам, Enter или пробел — применить.';
  }

  function setTool(tool) {
    if (tool !== 'paint' && tool !== 'erase') return;
    state.tool = tool;
    syncToolButtons();
    els.weekGrid.setAttribute('aria-label', weekGridLabel());
    els.weekGrid.setAttribute('data-tool', tool);
  }

  function renderWeek() {
    var week = state.schedule.week;
    var g = state.gridFocus;
    if (g.day < 0 || g.day > 6 || g.hour < 0 || g.hour > 23) state.gridFocus = { day: 0, hour: 9 };
    if (state.copySource < 0 || state.copySource > 4) state.copySource = 0;
    var html = '<div class="week-corner" aria-hidden="true">время</div>';
    var h;
    var d;
    for (h = 0; h < 24; h += 1) html += '<div class="hour-head" aria-hidden="true">' + pad2(h) + '</div>';
    for (d = 0; d < 7; d += 1) {
      var has = week[d].length > 0;
      var dayCls = 'day-button' + (d === state.editDay ? ' is-selected' : '') + (has ? ' is-on' : '');
      html += '<div class="day-label"><button type="button" class="' + dayCls + '" data-day-link="' + d + '" aria-label="' + esc(WEEKDAY_FULL[d]) + ': открыть точный ввод" title="' + esc(WEEKDAY_FULL[d]) + ' — открыть точный ввод"><span class="day-abbr" aria-hidden="true">' + WEEKDAY_SHORT[d] + '</span><span class="day-state-dot" aria-hidden="true"></span></button></div>';
      for (h = 0; h < 24; h += 1) html += hourCellHtml(d, h, week[d]);
    }
    els.weekGrid.innerHTML = html;
    els.weekGrid.setAttribute('aria-label', weekGridLabel());
    els.weekGrid.setAttribute('data-tool', state.tool);
    syncToolButtons();
    els.weekZoneNote.textContent = 'Активные окна по часам: ' + zoneDescription(state.schedule.timeZone) + '. Праздники, переносы и исключения читаются в этом же поясе.';
    var total = 0;
    for (d = 0; d < 7; d += 1) total += sumIntervals(week[d]);
    els.weekTotal.textContent = total ? 'Всего ' + formatHoursMinutes(total) + ' в неделю' : 'Неделя пуста — нарисуйте первое окно.';
    var options = '';
    for (d = 0; d < 5; d += 1) options += '<option value="' + d + '">' + WEEKDAY_SHORT[d] + '</option>';
    els.copySource.innerHTML = options;
    els.copySource.value = String(state.copySource);
    els.btnUndo.disabled = state.undoStack.length === 0;
    els.btnRedo.disabled = state.redoStack.length === 0;
  }


  function clearInputInvalid(container) {
    var inputs = container.querySelectorAll('.time-input');
    for (var i = 0; i < inputs.length; i += 1) inputs[i].removeAttribute('aria-invalid');
  }

  function showEditorError(container, message) {
    var err = container.querySelector('[data-editor-error]');
    if (!err) return;
    err.textContent = message || '';
    err.hidden = !message;
  }

  function parseIntervalsFromEditor(container) {
    clearInputInvalid(container);
    var rows = container.querySelectorAll('.interval-row');
    var raw = [];
    for (var i = 0; i < rows.length; i += 1) {
      var row = rows[i];
      var startInput = row.querySelector('[data-edge="start"]');
      var endInput = row.querySelector('[data-edge="end"]');
      var start = parseClockValue(startInput ? startInput.value : '', false);
      if (start === null) {
        if (startInput) startInput.setAttribute('aria-invalid', 'true');
        return { ok: false, error: 'Строка ' + (i + 1) + ': начало интервала — введите время в формате ЧЧ:ММ (от 00:00 до 23:59).' };
      }
      var end = parseClockValue(endInput ? endInput.value : '', true);
      if (end === null) {
        if (endInput) endInput.setAttribute('aria-invalid', 'true');
        return { ok: false, error: 'Строка ' + (i + 1) + ': конец интервала — введите время в формате ЧЧ:ММ (до 24:00).' };
      }
      if (start >= end) {
        if (startInput) startInput.setAttribute('aria-invalid', 'true');
        if (endInput) endInput.setAttribute('aria-invalid', 'true');
        return { ok: false, error: 'Строка ' + (i + 1) + ': конец интервала должен быть позже начала.' };
      }
      raw.push([start, end]);
    }
    var normalized = normalizeRawIntervals(raw);
    if (!normalized.ok) return normalized;
    return { ok: true, raw: raw, intervals: normalized.intervals };
  }

  function intervalEditorHtml(intervals, opts) {
    opts = opts || {};
    var html = '';
    var context = opts.rowContext || 'Интервал';
    var i;
    if (!intervals.length) html += '<p class="empty-note">' + esc(opts.emptyText || 'Окон нет.') + '</p>';
    for (i = 0; i < intervals.length; i += 1) {
      var a = intervals[i][0];
      var b = intervals[i][1];
      html += '<div class="interval-row" data-index="' + i + '">' +
        '<input class="time-input" data-edge="start" type="text" inputmode="numeric" autocomplete="off" maxlength="5" spellcheck="false" value="' + formatClock(a) + '" aria-label="' + esc(context + ': начало, строка ' + (i + 1)) + '">' +
        '<span class="interval-dash" aria-hidden="true">—</span>' +
        '<input class="time-input" data-edge="end" type="text" inputmode="numeric" autocomplete="off" maxlength="5" spellcheck="false" value="' + formatClock(b) + '" aria-label="' + esc(context + ': конец, строка ' + (i + 1)) + '">' +
        '<button type="button" class="icon-btn remove-interval" data-action="remove-interval" data-index="' + i + '" aria-label="Удалить интервал ' + (i + 1) + '" title="Удалить интервал">×</button>' +
      '</div>';
    }
    html += '<button type="button" class="btn btn-add" data-action="add-interval">' + esc(opts.addLabel || '+ Добавить интервал') + '</button>';
    html += '<p class="form-error editor-error" data-editor-error role="alert" hidden></p>';
    return html;
  }

  function renderPrecision() {
    var s = state.schedule;
    var d = state.editDay;
    if (d < 0 || d > 6) { d = 0; state.editDay = 0; }
    if (state.specialTab !== 'holiday' && state.specialTab !== 'workday') state.specialTab = 'holiday';
    var html = '';
    for (var i = 0; i < 7; i += 1) {
      html += '<button type="button" class="day-tab' + (i === d ? ' is-active' : '') + '" data-edit-day="' + i + '" aria-pressed="' + (i === d ? 'true' : 'false') + '">' + WEEKDAY_SHORT[i] + '</button>';
    }
    els.dayTabs.innerHTML = html;
    els.editDayTitle.textContent = WEEKDAY_FULL[d] + ' · ' + formatHoursMinutes(sumIntervals(s.week[d]));
    els.dayEditor.innerHTML = intervalEditorHtml(s.week[d], {
      emptyText: 'Окон нет — день свободен.',
      addLabel: '+ Добавить интервал',
      rowContext: WEEKDAY_FULL[d]
    });
    var tabs = [['holiday', 'Праздник'], ['workday', 'Рабочий перенос']];
    html = '';
    for (i = 0; i < tabs.length; i += 1) {
      html += '<button type="button" class="special-tab' + (tabs[i][0] === state.specialTab ? ' is-active' : '') + '" data-special-tab="' + tabs[i][0] + '" aria-pressed="' + (tabs[i][0] === state.specialTab ? 'true' : 'false') + '">' + tabs[i][1] + '</button>';
    }
    els.specialTabs.innerHTML = html;
    var kind = state.specialTab;
    var special = s[kind];
    els.specialMeta.textContent = (kind === 'holiday' ? 'Праздник' : 'Рабочий перенос') + ' · ' + formatHoursMinutes(sumIntervals(special));
    els.specialEditor.innerHTML = intervalEditorHtml(special, {
      emptyText: kind === 'holiday' ? 'Окон нет — праздник без активности.' : 'Окон нет — рабочий перенос без активности.',
      addLabel: '+ Добавить интервал',
      rowContext: kind === 'holiday' ? 'Праздник' : 'Рабочий перенос'
    });
    if (kind === 'holiday') {
      els.specialHint.textContent = 'Применяется к датам из списка праздников выбранной страны, если на дату нет исключения.';
    } else if (s.calendar.useWorkdays) {
      els.specialHint.textContent = 'Применяется к рабочим субботам и воскресеньям из календаря. Недельное правило для них не действует.';
    } else {
      els.specialHint.textContent = 'Сейчас не учитывается: включите «Учитывать рабочие переносы» в разделе «Календарь», чтобы этот тип дня применялся.';
    }
  }

  function renderExceptionsList() {
    var list = state.schedule.exceptions;
    if (!list.length) {
      els.exceptionsList.innerHTML = '<p class="empty-state">Пока нет исключений. Добавьте отпуск, выходной или особенный период.</p>';
      return;
    }
    var html = '';
    for (var i = 0; i < list.length; i += 1) {
      var ex = list[i];
      var title = formatIsoRangeHuman(ex.from, ex.to);
      var days = daysInclusive(ex.from, ex.to);
      var count = days + ' ' + plural(days, 'день', 'дня', 'дней');
      var hasWindows = ex.intervals.length > 0;
      var windows = hasWindows ? formatIntervalsDisplay(ex.intervals) : 'Без окон — выходной';
      html += '<article class="exception-card" data-exception-index="' + i + '">' +
        '<div class="exception-main">' +
          '<div class="exception-period"><strong>' + esc(title) + '</strong><span class="exception-days">' + esc(count) + '</span></div>' +
          '<p class="exception-windows' + (hasWindows ? '' : ' is-off') + '">' + esc(windows) + '</p>' +
        '</div>' +
        '<div class="exception-actions">' +
          '<button type="button" class="btn btn-small exception-action" data-ex-action="edit" data-index="' + i + '" aria-label="' + esc('Изменить исключение: ' + title) + '">Изменить</button>' +
          '<button type="button" class="btn btn-small exception-action is-danger" data-ex-action="delete" data-index="' + i + '" aria-label="' + esc('Удалить исключение: ' + title) + '">Удалить</button>' +
        '</div>' +
      '</article>';
    }
    els.exceptionsList.innerHTML = html;
  }

  function renderCalendar() {
    var s = state.schedule;
    var cal = s.calendar;
    els.countrySelect.value = cal.country;
    els.timeZoneSelect.value = s.timeZone;
    els.calendarYears.textContent = cal.years.length ? formatYears(cal.years) : 'нет данных';
    els.useWorkdays.checked = cal.useWorkdays;
    els.calendarSummary.textContent = COUNTRY_NAMES[cal.country] + ' · ' + (cal.years.length ? 'годы: ' + formatYears(cal.years) : 'годы не заданы');
    els.calendarCounts.textContent = cal.country === 'NONE'
      ? 'Праздничные даты и рабочие переносы не подключены.'
      : 'Нерабочих дат: ' + cal.holidays.length + ' · рабочих переносов: ' + cal.workdays.length;
    renderExceptionsList();
  }


  function textOf(value) {
    if (Array.isArray(value)) return value.filter(Boolean).join(' ');
    if (value === null || value === undefined) return '';
    return String(value);
  }

  function round3(value) { return (Math.round(value * 1000) / 1000).toString(); }

  function pointAtAngle(radius, angleDeg) {
    var rad = angleDeg * Math.PI / 180;
    return [radius * Math.sin(rad), -radius * Math.cos(rad)];
  }

  function pointAtMinute(radius, minute) {
    return pointAtAngle(radius, minute * 360 / MINUTES_PER_WEEK);
  }

  function pairText(point) { return round3(point[0]) + ' ' + round3(point[1]); }

  function wedgePath(aMin, bMin, rInner, rOuter) {
    var aOuter = pointAtMinute(rOuter, aMin);
    var bOuter = pointAtMinute(rOuter, bMin);
    var bInner = pointAtMinute(rInner, bMin);
    var aInner = pointAtMinute(rInner, aMin);
    return 'M' + pairText(aOuter) + ' A' + rOuter + ' ' + rOuter + ' 0 0 1 ' + pairText(bOuter) +
      ' L' + pairText(bInner) + ' A' + rInner + ' ' + rInner + ' 0 0 0 ' + pairText(aInner) + ' Z';
  }

  function arcStrokePath(radius, aMin, bMin) {
    var a = pointAtMinute(radius, aMin);
    var b = pointAtMinute(radius, bMin);
    var large = (bMin - aMin) > MINUTES_PER_WEEK / 2 ? 1 : 0;
    return 'M' + pairText(a) + ' A' + radius + ' ' + radius + ' 0 ' + large + ' 1 ' + pairText(b);
  }

  function dialMarkup(p, minute, displayActive, schedule, msk) {
    var activeDay = Math.floor(minute / 1440);
    var angle = minute * 360 / MINUTES_PER_WEEK;
    var tail = pointAtAngle(67, angle);
    var tip = pointAtAngle(100, angle);
    var stateWord = !schedule.enabled ? 'ВЫКЛЮЧЕНО' : displayActive ? 'ДЕЙСТВУЕТ' : 'НЕ ДЕЙСТВУЕТ';
    var stateClass = 'dial-state' + (!schedule.enabled ? ' is-disabled' : displayActive ? ' is-active' : '');
    var desc = WEEKDAY_FULL[activeDay] + ', ' + mskClockText(state.simMs) + ' МСК. ' +
      (!schedule.enabled ? 'Расписание выключено.' : displayActive ? 'Сейчас действует.' : 'Сейчас не действует.') +
      ' Причина: ' + (textOf(p.reason) || 'не указана') + '.';
    var html = '<svg viewBox="-180 -180 360 360" role="img" aria-labelledby="dialTitle dialDesc" focusable="false">' +
      '<title id="dialTitle">Недельный циферблат, время по МСК</title>' +
      '<desc id="dialDesc">' + esc(desc) + '</desc>' +
      '<defs><marker id="dialArrow" markerUnits="userSpaceOnUse" markerWidth="9" markerHeight="9" refX="8" refY="5" orient="auto"><path d="M0 0L10 5L0 10Z" fill="#ca523a"/></marker></defs>' +
      '<circle class="dial-frame" r="176"/>' +
      '<circle class="dial-base" r="173"/>';
    for (var d = 0; d < 7; d += 1) {
      var cls = 'dial-wedge' + (d % 2 === 1 ? ' is-alt' : '') + (d === activeDay ? ' is-today' : '');
      html += '<path class="' + cls + '" d="' + wedgePath(d * 1440, (d + 1) * 1440, 104, 170) + '"/>';
    }
    var rawSegments = Array.isArray(p.segments) ? p.segments : [];
    var safeSegments = [];
    for (var i = 0; i < rawSegments.length; i += 1) {
      var seg = rawSegments[i];
      if (!seg || seg.length !== 2) continue;
      if (typeof seg[0] !== 'number' || typeof seg[1] !== 'number') continue;
      if (seg[0] < 0 || seg[1] > MINUTES_PER_WEEK || seg[1] <= seg[0]) continue;
      safeSegments.push([seg[0], seg[1]]);
    }
    var segments = mergeIntervals(safeSegments);
    for (i = 0; i < segments.length; i += 1) {
      if (segments[i][1] - segments[i][0] >= MINUTES_PER_WEEK) {
        html += '<circle class="dial-active-arc" r="162"/>';
      } else {
        html += '<path class="dial-active-arc" d="' + arcStrokePath(162, segments[i][0], segments[i][1]) + '"/>';
      }
    }
    html += '<circle class="dial-outline" r="170"/><circle class="dial-inner-disc" r="103"/>';
    for (d = 0; d < 7; d += 1) {
      var point = pointAtMinute(136, d * 1440 + 720);
      html += '<text class="dial-day-label' + (d === activeDay ? ' is-today' : '') + '" x="' + round3(point[0]) + '" y="' + round3(point[1] + 4) + '">' + WEEKDAY_SHORT[d].toUpperCase() + '</text>';
    }
    html += '<text class="dial-weekday" x="0" y="-21">' + WEEKDAY_UPPER[activeDay] + '</text>' +
      '<text class="dial-time" x="0" y="13">' + mskClockText(state.simMs) + '</text>' +
      '<text class="' + stateClass + '" x="0" y="34">' + stateWord + '</text>' +
      '<g class="dial-hand" aria-hidden="true">' +
        '<line x1="' + round3(tail[0]) + '" y1="' + round3(tail[1]) + '" x2="' + round3(tip[0]) + '" y2="' + round3(tip[1]) + '" marker-end="url(#dialArrow)"/>' +
        '<circle cx="' + round3(tail[0]) + '" cy="' + round3(tail[1]) + '" r="2.6"/>' +
      '</g>' +
    '</svg>';
    return html;
  }

  function previewFailure(error) {
    els.dialWrap.innerHTML = '<div class="empty-state">Циферблат недоступен: ' + esc(errorMessage(error)) + '</div>';
    els.dialWrap.classList.add('is-disabled');
    els.momentHuman.textContent = mskMomentText(state.simMs);
    els.statusPill.classList.remove('is-active');
    els.statusPill.classList.add('is-disabled');
    els.statusText.textContent = 'Ошибка расчёта';
    els.untilText.hidden = true;
    els.previewReason.textContent = 'Не удалось построить предпросмотр';
    els.previewWarning.hidden = false;
    els.previewWarning.textContent = errorMessage(error);
    els.weekMinute.textContent = '—';
    els.ruleDateShort.textContent = '—';
    els.resolveDate.textContent = '';
    els.resolveReason.textContent = 'Нет данных о правиле дня.';
    els.resolveWarning.hidden = true;
    els.scrubOut.textContent = '—';
  }

  function renderPreview() {
    var schedule = state.schedule;
    els.modeBadge.textContent = state.live ? 'Сейчас' : 'Перемотка';
    els.modeBadge.classList.toggle('is-live', state.live);
    var p;
    try {
      p = window.Engine.preview(schedule, Math.floor(state.simMs));
    } catch (err) {
      previewFailure(err);
      return;
    }
    var minute = Number.isInteger(p.minute) ? p.minute : mskWeekMinute(state.simMs);
    minute = ((minute % MINUTES_PER_WEEK) + MINUTES_PER_WEEK) % MINUTES_PER_WEEK;
    var active = p.active === true;
    var displayActive = active && schedule.enabled;
    var msk = mskParts(state.simMs);
    var ruleDate = isoDateAt(state.simMs, schedule.timeZone);
    var ruleParts = parseIsoDateParts(ruleDate);
    var ruleDateShort = ruleParts ? WEEKDAY_SHORT[ruleParts.weekday] + ', ' + formatIsoShort(ruleDate) + ' · ' + ZONE_ABBR[schedule.timeZone] : ruleDate;

    els.statusPill.classList.remove('is-active', 'is-disabled');
    if (!schedule.enabled) {
      els.statusText.textContent = 'Выключено';
      els.statusPill.classList.add('is-disabled');
      els.untilText.hidden = false;
      els.untilText.textContent = 'Расписание выключено в настройках';
    } else if (active) {
      els.statusText.textContent = 'Действует';
      els.statusPill.classList.add('is-active');
    } else {
      els.statusText.textContent = 'Не действует';
    }
    if (schedule.enabled) {
      if (!schedule.countdown) {
        els.untilText.hidden = true;
        els.untilText.textContent = '';
      } else if (p.until === null || p.until === undefined) {
        els.untilText.hidden = false;
        els.untilText.textContent = 'До смены: не предусмотрена';
      } else {
        els.untilText.hidden = false;
        els.untilText.textContent = 'До смены: ' + formatDuration(Math.max(1, p.until));
      }
    }

    els.previewReason.textContent = textOf(p.reason) || 'Правило не указано';
    var warning = textOf(p.warning);
    els.previewWarning.textContent = warning;
    els.previewWarning.hidden = !warning;
    els.weekMinute.textContent = String(minute);
    els.ruleDateShort.textContent = ruleDateShort;

    try {
      var resolved = window.Engine.resolve(schedule, ruleDate);
      els.resolveDate.textContent = ' · ' + formatIsoDay(ruleDate) + ' · ' + zoneDescription(schedule.timeZone);
      els.resolveReason.textContent = textOf(resolved.reason) + ' · ' + formatIntervalsDisplay(resolved.intervals);
      var resolveWarning = textOf(resolved.warning);
      els.resolveWarning.textContent = resolveWarning;
      els.resolveWarning.hidden = !resolveWarning;
    } catch (err) {
      els.resolveDate.textContent = '';
      els.resolveReason.textContent = 'Не удалось определить правило дня: ' + errorMessage(err);
      els.resolveWarning.hidden = true;
    }

    els.momentHuman.textContent = mskMomentText(state.simMs);
    els.dialWrap.innerHTML = dialMarkup(p, minute, displayActive, schedule, msk);
    els.dialWrap.classList.toggle('is-disabled', !schedule.enabled);
    if (document.activeElement !== els.previewDate) els.previewDate.value = mskInputValue(state.simMs);
    els.scrubber.value = String(minute);
    els.scrubOut.textContent = mskClockText(state.simMs) + ' · ' + minute + ' мин';
  }


  function armClock() {
    if (state.clockTimer) {
      clearTimeout(state.clockTimer);
      state.clockTimer = null;
    }
    if (!state.live) return;
    var delay = 60000 - (Date.now() % 60000) + 40;
    state.clockTimer = setTimeout(function () {
      state.clockTimer = null;
      if (!state.live) return;
      state.simMs = Date.now();
      renderPreview();
      armClock();
    }, delay);
  }

  function goLive() {
    state.live = true;
    state.simMs = Date.now();
    renderPreview();
    armClock();
  }

  function goManual(ms) {
    state.live = false;
    state.simMs = ms;
    renderPreview();
    armClock();
  }

  function onPreviewDateChange() {
    var ms = parseMskInput(els.previewDate.value);
    if (ms === null) {
      showToast('Не удалось прочитать дату и время. Укажите момент в формате ДД.ММ.ГГГГ ЧЧ:ММ.', 'error');
      els.previewDate.value = mskInputValue(state.simMs);
      return;
    }
    goManual(ms);
  }

  function shiftMoment(deltaMinutes) {
    goManual(Math.floor(state.simMs / 60000) * 60000 + deltaMinutes * 60000);
  }

  function onScrubInput() {
    var value = Number(els.scrubber.value);
    if (!isFinite(value)) return;
    goManual(startOfMskWeek(state.simMs) + value * 60000);
  }

  function cellFromTarget(target) {
    if (!target || typeof target.closest !== 'function') return null;
    var btn = target.closest('.hour-cell');
    if (!btn || !els.weekGrid.contains(btn)) return null;
    var day = Number(btn.getAttribute('data-day'));
    var hour = Number(btn.getAttribute('data-hour'));
    if (!isFinite(day) || !isFinite(hour) || day < 0 || day > 6 || hour < 0 || hour > 23) return null;
    return { btn: btn, day: day, hour: hour };
  }

  function cellKey(day, hour) { return day + ':' + hour; }

  function applyHourToWeek(week, day, hour, tool) {
    var start = hour * 60;
    var end = start + 60;
    var before = week[day];
    var next = tool === 'paint' ? mergeIntervals(before.concat([[start, end]])) : subtractRange(before, start, end);
    if (JSON.stringify(next) === JSON.stringify(before)) return false;
    week[day] = next;
    return true;
  }

  function applyCellAction(hit) {
    var candidate = clone(state.schedule);
    if (!applyHourToWeek(candidate.week, hit.day, hit.hour, state.tool)) return;
    state.gridFocus = { day: hit.day, hour: hit.hour };
    commit(candidate);
  }

  function focusGridCell(day, hour) {
    day = Math.max(0, Math.min(6, day));
    hour = Math.max(0, Math.min(23, hour));
    state.gridFocus = { day: day, hour: hour };
    var current = els.weekGrid.querySelector('.hour-cell[tabindex="0"]');
    var target = els.weekGrid.querySelector('.hour-cell[data-day="' + day + '"][data-hour="' + hour + '"]');
    if (!target) return;
    if (current && current !== target) current.tabIndex = -1;
    target.tabIndex = 0;
    target.focus();
  }

  function applyDragCell(day, hour, btn) {
    var drag = state.drag;
    if (!drag) return;
    var key = cellKey(day, hour);
    if (drag.lastKey === key) return;
    drag.lastKey = key;
    var changed = applyHourToWeek(state.schedule.week, day, hour, drag.tool);
    if (changed) {
      drag.changed = true;
      updateHourCellDom(btn, day, hour, state.schedule.week[day]);
    }
  }

  function finishGridDrag(e) {
    var drag = state.drag;
    if (!drag) return;
    if (e && e.pointerId !== undefined && e.pointerId !== drag.pointerId) return;
    state.drag = null;
    try {
      if (els.weekGrid.hasPointerCapture && els.weekGrid.hasPointerCapture(drag.pointerId)) els.weekGrid.releasePointerCapture(drag.pointerId);
    } catch (err) { /* указатель уже отпущен */ }
    if (!drag.changed) return;
    var check = validateCandidate(state.schedule);
    if (!check.ok) {
      try { state.schedule = JSON.parse(drag.before); } catch (ignore) {}
      showToast('Не удалось изменить сетку: ' + check.error, 'error');
      renderAll();
      return;
    }
    state.undoStack.push(drag.before);
    if (state.undoStack.length > MAX_HISTORY) state.undoStack.shift();
    state.redoStack = [];
    saveLocal();
    renderAll();
  }

  function onGridPointerDown(e) {
    if (e.button !== 0) return;
    var hit = cellFromTarget(e.target);
    if (!hit) return;
    state.gridFocus = { day: hit.day, hour: hit.hour };
    if (e.pointerType === 'mouse') {
      e.preventDefault();
      state.touchKey = null;
      state.drag = { pointerId: e.pointerId, before: JSON.stringify(state.schedule), lastKey: '', changed: false, tool: state.tool };
      try { els.weekGrid.setPointerCapture(e.pointerId); } catch (err) { /* без захвата тоже работает */ }
      applyDragCell(hit.day, hit.hour, hit.btn);
    } else {
      state.touchKey = cellKey(hit.day, hit.hour);
    }
  }

  function onGridPointerMove(e) {
    var drag = state.drag;
    if (!drag || e.pointerId !== drag.pointerId) return;
    if ((e.buttons & 1) === 0) {
      finishGridDrag(e);
      return;
    }
    var hit = cellFromTarget(document.elementFromPoint(e.clientX, e.clientY));
    if (!hit) return;
    applyDragCell(hit.day, hit.hour, hit.btn);
  }

  function onGridClick(e) {
    var hit = cellFromTarget(e.target);
    if (!hit) return;
    if (e.detail === 0) {
      state.touchKey = null;
      applyCellAction(hit);
      return;
    }
    var key = cellKey(hit.day, hit.hour);
    if (state.touchKey === key) {
      state.touchKey = null;
      applyCellAction(hit);
    }
  }

  function onGridKeyDown(e) {
    var hit = cellFromTarget(e.target);
    if (!hit) return;
    var day = hit.day;
    var hour = hit.hour;
    var handled = true;
    if (e.key === 'ArrowLeft') hour -= 1;
    else if (e.key === 'ArrowRight') hour += 1;
    else if (e.key === 'ArrowUp') day -= 1;
    else if (e.key === 'ArrowDown') day += 1;
    else if (e.key === 'Home') hour = 0;
    else if (e.key === 'End') hour = 23;
    else handled = false;
    if (!handled) return;
    e.preventDefault();
    focusGridCell(day, hour);
  }

  function onGridFocusIn(e) {
    var hit = cellFromTarget(e.target);
    if (!hit) return;
    state.gridFocus = { day: hit.day, hour: hit.hour };
    var current = els.weekGrid.querySelector('.hour-cell[tabindex="0"]');
    if (current && current !== hit.btn) current.tabIndex = -1;
    hit.btn.tabIndex = 0;
  }

  function onDayLinkClick(e) {
    var btn = e.target.closest ? e.target.closest('[data-day-link]') : null;
    if (!btn || !els.weekGrid.contains(btn)) return;
    var day = Number(btn.getAttribute('data-day-link'));
    if (!isFinite(day) || day < 0 || day > 6) return;
    state.editDay = day;
    renderAll();
    var tab = els.dayTabs.querySelector('[data-edit-day="' + day + '"]');
    if (tab) {
      tab.focus();
      if (tab.scrollIntoView) tab.scrollIntoView({ block: 'nearest' });
    }
  }

  function onDayTabClick(e) {
    var btn = e.target.closest ? e.target.closest('[data-edit-day]') : null;
    if (!btn) return;
    state.editDay = Number(btn.getAttribute('data-edit-day'));
    renderPrecision();
    var next = els.dayTabs.querySelector('[data-edit-day="' + state.editDay + '"]');
    if (next) next.focus();
  }

  function onSpecialTabClick(e) {
    var btn = e.target.closest ? e.target.closest('[data-special-tab]') : null;
    if (!btn) return;
    state.specialTab = btn.getAttribute('data-special-tab');
    renderPrecision();
    var next = els.specialTabs.querySelector('[data-special-tab="' + state.specialTab + '"]');
    if (next) next.focus();
  }

  function intervalContainerKind(container) {
    if (container.id === 'dayEditor') return 'day';
    if (container.id === 'specialEditor') return 'special';
    if (container.id === 'exceptionIntervals') return 'exception';
    return null;
  }

  function onEditorChange(e) {
    var input = e.target.closest ? e.target.closest('.time-input') : null;
    if (!input) return;
    var container = input.closest('#dayEditor, #specialEditor, #exceptionIntervals');
    if (!container) return;
    var kind = intervalContainerKind(container);
    if (!kind) return;
    var parsed = parseIntervalsFromEditor(container);
    if (!parsed.ok) {
      showEditorError(container, parsed.error);
      return;
    }
    showEditorError(container, '');
    if (kind === 'exception') {
      if (state.exceptionDraft) state.exceptionDraft.intervals = parsed.intervals;
      clearExceptionError();
      return;
    }
    var candidate = clone(state.schedule);
    if (kind === 'day') candidate.week[state.editDay] = parsed.intervals;
    else candidate[state.specialTab] = parsed.intervals;
    commit(candidate, { skipPrecision: true });
  }

  function onEditorClick(e) {
    var btn = e.target.closest ? e.target.closest('button[data-action]') : null;
    if (!btn) return;
    var container = btn.closest('#dayEditor, #specialEditor, #exceptionIntervals');
    if (!container) return;
    var action = btn.getAttribute('data-action');
    if (action !== 'add-interval' && action !== 'remove-interval') return;
    var kind = intervalContainerKind(container);
    if (!kind) return;
    var parsed = parseIntervalsFromEditor(container);
    if (!parsed.ok) {
      showEditorError(container, parsed.error);
      return;
    }
    showEditorError(container, '');
    var raw = [];
    for (var r = 0; r < parsed.raw.length; r += 1) raw.push([parsed.raw[r][0], parsed.raw[r][1]]);
    var focusStart = null;
    if (action === 'remove-interval') {
      var idx = Number(btn.getAttribute('data-index'));
      if (!isFinite(idx) || idx < 0 || idx >= raw.length) {
        showEditorError(container, 'Не удалось найти интервал для удаления.');
        return;
      }
      raw.splice(idx, 1);
    } else {
      var gap = findFreeGap(parsed.intervals, 60);
      if (!gap) {
        showEditorError(container, 'Свободного времени не осталось — сначала освободите место.');
        return;
      }
      focusStart = gap[0];
      raw.push([gap[0], gap[1]]);
    }
    var normalized = normalizeRawIntervals(raw);
    if (!normalized.ok) {
      showEditorError(container, normalized.error);
      return;
    }
    var nextIntervals = normalized.intervals;
    var focusIndex = -1;
    if (focusStart !== null) {
      for (var fi = 0; fi < nextIntervals.length; fi += 1) {
        if (nextIntervals[fi][0] <= focusStart && focusStart < nextIntervals[fi][1]) { focusIndex = fi; break; }
      }
    }
    if (kind === 'exception') {
      if (!state.exceptionDraft) return;
      state.exceptionDraft.intervals = nextIntervals;
      clearExceptionError();
      renderExceptionIntervalEditor();
      var exInput = focusIndex >= 0 ? els.exceptionIntervals.querySelector('.interval-row[data-index="' + focusIndex + '"] [data-edge="start"]') : null;
      if (exInput) exInput.focus();
      else if (action === 'remove-interval') {
        var exAdd = els.exceptionIntervals.querySelector('[data-action="add-interval"]');
        if (exAdd) exAdd.focus();
      }
      return;
    }
    var candidate = clone(state.schedule);
    if (kind === 'day') candidate.week[state.editDay] = nextIntervals;
    else candidate[state.specialTab] = nextIntervals;
    var ok = commit(candidate, { skipPrecision: true });
    if (!ok) return;
    renderPrecision();
    var liveContainer = kind === 'day' ? els.dayEditor : els.specialEditor;
    var target = focusIndex >= 0 ? liveContainer.querySelector('.interval-row[data-index="' + focusIndex + '"] [data-edge="start"]') : null;
    if (target) target.focus();
    else if (action === 'remove-interval') {
      var add = liveContainer.querySelector('[data-action="add-interval"]');
      if (add) add.focus();
    }
  }

  function showExceptionError(message) {
    els.exceptionError.textContent = message || '';
    els.exceptionError.hidden = !message;
  }

  function clearExceptionError() { showExceptionError(''); }

  function renderExceptionIntervalEditor() {
    if (!state.exceptionDraft) return;
    els.exceptionIntervals.innerHTML = intervalEditorHtml(state.exceptionDraft.intervals, {
      emptyText: 'Окон нет — весь период выходной.',
      addLabel: '+ Добавить окно',
      rowContext: 'Исключение'
    });
  }

  function openExceptionDialog(index) {
    var editing = typeof index === 'number' && isFinite(index) && index >= 0 && index < state.schedule.exceptions.length;
    if (editing) {
      var ex = state.schedule.exceptions[index];
      state.exceptionDraft = { index: index, intervals: clone(ex.intervals) };
      els.exceptionFrom.value = ex.from;
      els.exceptionTo.value = ex.to;
      els.exceptionTitle.textContent = 'Изменить исключение';
    } else {
      var date = isoDateAt(state.simMs, state.schedule.timeZone);
      state.exceptionDraft = { index: null, intervals: [] };
      els.exceptionFrom.value = date;
      els.exceptionTo.value = date;
      els.exceptionTitle.textContent = 'Новое исключение';
    }
    clearExceptionError();
    renderExceptionIntervalEditor();
    showEditorError(els.exceptionIntervals, '');
    if (typeof els.exceptionDialog.showModal === 'function') {
      if (!els.exceptionDialog.open) els.exceptionDialog.showModal();
    } else {
      els.exceptionDialog.setAttribute('open', '');
    }
    setTimeout(function () {
      if (els.exceptionDialog.open || els.exceptionDialog.hasAttribute('open')) els.exceptionFrom.focus();
    }, 0);
  }

  function closeExceptionDialog() {
    if (typeof els.exceptionDialog.close === 'function' && els.exceptionDialog.open) els.exceptionDialog.close();
    else els.exceptionDialog.removeAttribute('open');
  }

  function onExceptionDialogClose() {
    if (!els.exceptionDialog.open) state.exceptionDraft = null;
  }

  function onExceptionBackdropClick(e) {
    if (e.target === els.exceptionDialog) closeExceptionDialog();
  }

  function onExceptionFieldInput() { clearExceptionError(); }

  function onExceptionSubmit(e) {
    e.preventDefault();
    clearExceptionError();
    var from = els.exceptionFrom.value;
    var to = els.exceptionTo.value;
    if (!from || !to) {
      showExceptionError('Укажите обе даты периода.');
      return;
    }
    if (!isValidIsoDate(from) || !isValidIsoDate(to)) {
      showExceptionError('Даты должны существовать и иметь формат ГГГГ-ММ-ДД.');
      return;
    }
    if (from > to) {
      showExceptionError('Дата начала периода не может быть позже даты окончания.');
      return;
    }
    var parsed = parseIntervalsFromEditor(els.exceptionIntervals);
    if (!parsed.ok) {
      showEditorError(els.exceptionIntervals, parsed.error);
      var invalid = els.exceptionIntervals.querySelector('[aria-invalid="true"]');
      if (invalid) invalid.focus();
      return;
    }
    showEditorError(els.exceptionIntervals, '');
    var draft = state.exceptionDraft || { index: null, intervals: parsed.intervals };
    for (var i = 0; i < state.schedule.exceptions.length; i += 1) {
      if (draft.index !== null && i === draft.index) continue;
      var other = state.schedule.exceptions[i];
      if (from <= other.to && other.from <= to) {
        showExceptionError('Период пересекается с исключением ' + formatIsoRangeHuman(other.from, other.to) + '. Измените даты или сначала удалите пересечение.');
        return;
      }
    }
    var candidate = clone(state.schedule);
    var entry = { from: from, to: to, intervals: parsed.intervals };
    if (draft.index === null || draft.index === undefined) candidate.exceptions.push(entry);
    else candidate.exceptions[draft.index] = entry;
    candidate.exceptions.sort(function (a, b) {
      if (a.from === b.from) return a.to < b.to ? -1 : a.to > b.to ? 1 : 0;
      return a.from < b.from ? -1 : 1;
    });
    var check = validateCandidate(candidate);
    if (!check.ok) {
      showExceptionError(check.error);
      return;
    }
    var ok = commit(candidate, { toast: draft.index === null ? 'Исключение добавлено.' : 'Исключение изменено.' });
    if (ok) closeExceptionDialog();
  }

  function onExceptionsListClick(e) {
    var btn = e.target.closest ? e.target.closest('button[data-ex-action]') : null;
    if (!btn || !els.exceptionsList.contains(btn)) return;
    var index = Number(btn.getAttribute('data-index'));
    if (!isFinite(index) || index < 0 || index >= state.schedule.exceptions.length) return;
    var action = btn.getAttribute('data-ex-action');
    if (action === 'edit') {
      openExceptionDialog(index);
    } else if (action === 'delete') {
      var ex = state.schedule.exceptions[index];
      var candidate = clone(state.schedule);
      candidate.exceptions.splice(index, 1);
      commit(candidate, { toast: 'Исключение удалено: ' + formatIsoRangeHuman(ex.from, ex.to) + '.' });
    }
  }


  function onNameChange() {
    var candidate = clone(state.schedule);
    candidate.name = els.nameInput.value.trim();
    commit(candidate);
  }

  function onColorChange() {
    var candidate = clone(state.schedule);
    candidate.color = els.colorInput.value.toLowerCase();
    commit(candidate);
  }

  function onEnabledChange() {
    var candidate = clone(state.schedule);
    candidate.enabled = els.enabledInput.checked;
    commit(candidate);
  }

  function onCountdownChange() {
    var candidate = clone(state.schedule);
    candidate.countdown = els.countdownInput.checked;
    commit(candidate);
  }

  function onCountryChange() {
    var country = els.countrySelect.value;
    var source = window.Calendars ? window.Calendars[country] : null;
    if (!source) {
      showToast('В локальном наборе нет календаря для выбранной страны.', 'error');
      renderAll();
      return;
    }
    var candidate = clone(state.schedule);
    candidate.calendar = {
      country: country,
      years: source.years.slice(),
      holidays: source.holidays.slice(),
      workdays: source.workdays.slice(),
      useWorkdays: state.schedule.calendar.useWorkdays
    };
    commit(candidate, { toast: 'Загружен календарь: ' + COUNTRY_NAMES[country] + ' · ' + formatYears(candidate.calendar.years) + '.' });
  }

  function onTimeZoneChange() {
    var candidate = clone(state.schedule);
    candidate.timeZone = els.timeZoneSelect.value;
    commit(candidate, { toast: 'Часовой пояс расписания: ' + zoneDescription(candidate.timeZone) + '. Предпросмотр остаётся по МСК.' });
  }

  function onUseWorkdaysChange() {
    var candidate = clone(state.schedule);
    candidate.calendar.useWorkdays = els.useWorkdays.checked;
    commit(candidate);
  }

  function onCopySourceChange() {
    var value = Number(els.copySource.value);
    state.copySource = isFinite(value) && value >= 0 && value <= 4 ? value : 0;
  }

  function copyWeekdays() {
    var source = state.copySource;
    var candidate = clone(state.schedule);
    for (var d = 1; d <= 4; d += 1) candidate.week[d] = clone(candidate.week[source]);
    if (JSON.stringify(candidate) === JSON.stringify(state.schedule)) {
      showToast('Будни уже совпадают с ' + WEEKDAY_SHORT[source] + '.', 'ok');
      return;
    }
    commit(candidate, { toast: 'Будни скопированы из ' + WEEKDAY_SHORT[source] + ': Вт–Пт обновлены.' });
  }

  function onExportClick() {
    var check = validateCandidate(state.schedule);
    if (!check.ok) {
      showToast('Экспорт невозможен: ' + check.error, 'error');
      return;
    }
    try {
      var text = JSON.stringify(state.schedule, null, 2) + String.fromCharCode(10);
      var blob = new Blob([text], { type: 'application/json;charset=utf-8' });
      var url = URL.createObjectURL(blob);
      var a = document.createElement('a');
      a.href = url;
      a.download = 'w-clock.schedule.json';
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(function () { URL.revokeObjectURL(url); }, 1500);
      showToast('Файл w-clock.schedule.json скачан.', 'ok');
    } catch (err) {
      showToast('Не удалось скачать файл: ' + errorMessage(err), 'error');
    }
  }

  function onImportFileChange(e) {
    var file = e.target.files && e.target.files[0];
    els.importFile.value = '';
    if (!file) return;
    var reader = new FileReader();
    reader.onerror = function () { showToast('Не удалось прочитать файл.', 'error'); };
    reader.onload = function () {
      var text = String(reader.result === null || reader.result === undefined ? '' : reader.result);
      if (text.charCodeAt(0) === 0xFEFF) text = text.slice(1);
      var obj;
      try {
        obj = JSON.parse(text);
      } catch (err) {
        showToast('Импорт отменён: файл не является корректным JSON. ' + errorMessage(err), 'error');
        return;
      }
      var check = validateCandidate(obj);
      if (!check.ok) {
        showToast('Импорт отменён: расписание не прошло Engine.validate. ' + check.error, 'error');
        return;
      }
      if (!window.confirm('Заменить текущее расписание файлом «' + file.name + '»?')) return;
      loadSchedule(obj);
      showToast('Расписание импортировано: проверка Engine.validate пройдена.', 'ok');
    };
    reader.readAsText(file, 'utf-8');
  }

  function onTimeInputKeyDown(e) {
    if (e.key !== 'Enter') return;
    var target = e.target;
    if (target && target.classList && target.classList.contains('time-input')) {
      e.preventDefault();
      target.blur();
    }
  }

  function bindEvents() {
    els.btnDemo.addEventListener('click', function () { replaceWithTemplate('demo'); });
    els.btnBlank.addEventListener('click', function () { replaceWithTemplate('blank'); });
    els.btnImport.addEventListener('click', function () { els.importFile.click(); });
    els.btnExport.addEventListener('click', onExportClick);
    els.importFile.addEventListener('change', onImportFileChange);
    els.nameInput.addEventListener('change', onNameChange);
    els.colorInput.addEventListener('change', onColorChange);
    els.enabledInput.addEventListener('change', onEnabledChange);
    els.countdownInput.addEventListener('change', onCountdownChange);
    els.toolPaint.addEventListener('click', function () { setTool('paint'); });
    els.toolErase.addEventListener('click', function () { setTool('erase'); });
    els.copySource.addEventListener('change', onCopySourceChange);
    els.btnCopyWeekdays.addEventListener('click', copyWeekdays);
    els.btnUndo.addEventListener('click', undo);
    els.btnRedo.addEventListener('click', redo);
    els.weekGrid.addEventListener('pointerdown', onGridPointerDown);
    els.weekGrid.addEventListener('pointermove', onGridPointerMove);
    els.weekGrid.addEventListener('click', onGridClick);
    els.weekGrid.addEventListener('keydown', onGridKeyDown);
    els.weekGrid.addEventListener('focusin', onGridFocusIn);
    window.addEventListener('pointerup', finishGridDrag);
    window.addEventListener('pointercancel', finishGridDrag);
    window.addEventListener('blur', function () { if (state.drag) finishGridDrag(); });
    els.dayTabs.addEventListener('click', onDayTabClick);
    els.specialTabs.addEventListener('click', onSpecialTabClick);
    els.dayEditor.addEventListener('change', onEditorChange);
    els.dayEditor.addEventListener('click', onEditorClick);
    els.specialEditor.addEventListener('change', onEditorChange);
    els.specialEditor.addEventListener('click', onEditorClick);
    els.countrySelect.addEventListener('change', onCountryChange);
    els.timeZoneSelect.addEventListener('change', onTimeZoneChange);
    els.useWorkdays.addEventListener('change', onUseWorkdaysChange);
    els.exceptionsList.addEventListener('click', onExceptionsListClick);
    els.btnAddException.addEventListener('click', function () { openExceptionDialog(null); });
    els.exceptionIntervals.addEventListener('change', onEditorChange);
    els.exceptionIntervals.addEventListener('click', onEditorClick);
    els.exceptionForm.addEventListener('submit', onExceptionSubmit);
    els.exceptionForm.addEventListener('input', onExceptionFieldInput);
    els.btnExceptionClose.addEventListener('click', closeExceptionDialog);
    els.btnExceptionCancel.addEventListener('click', closeExceptionDialog);
    els.exceptionDialog.addEventListener('close', onExceptionDialogClose);
    els.exceptionDialog.addEventListener('click', onExceptionBackdropClick);
    els.previewDate.addEventListener('change', onPreviewDateChange);
    els.btnPrevHour.addEventListener('click', function () { shiftMoment(-60); });
    els.btnNextHour.addEventListener('click', function () { shiftMoment(60); });
    els.btnNow.addEventListener('click', goLive);
    els.scrubber.addEventListener('input', onScrubInput);
    document.addEventListener('keydown', onTimeInputKeyDown);
    document.addEventListener('visibilitychange', function () {
      if (!document.hidden && state.live) {
        state.simMs = Date.now();
        renderPreview();
        armClock();
      }
    });
  }

  function showFatal(message) {
    if (!els.fatalError) return;
    els.fatalError.textContent = message;
    els.fatalError.hidden = false;
    var buttons = document.querySelectorAll('.top-actions button');
    for (var i = 0; i < buttons.length; i += 1) buttons[i].disabled = true;
    document.title = 'W–Clock · Бумага — ошибка загрузки';
  }

  function checkDependencies() {
    var e = window.Engine;
    var c = window.Calendars;
    var engineOk = e && typeof e.demo === 'function' && typeof e.validate === 'function' && typeof e.resolve === 'function' && typeof e.preview === 'function';
    var calendarsOk = c && c.CN && c.RU && c.NONE &&
      Array.isArray(c.CN.years) && Array.isArray(c.CN.holidays) && Array.isArray(c.CN.workdays) &&
      Array.isArray(c.RU.years) && Array.isArray(c.RU.holidays) && Array.isArray(c.RU.workdays) &&
      Array.isArray(c.NONE.years) && Array.isArray(c.NONE.holidays) && Array.isArray(c.NONE.workdays);
    if (!engineOk || !calendarsOk) {
      showFatal('Не удалось запустить конструктор: не загружены локальные файлы engine.js и calendars.js. Положите их рядом с index.html и обновите страницу.');
      return false;
    }
    return true;
  }

  function loadInitial() {
    var restored = false;
    var hadBad = false;
    var raw = null;
    try { raw = window.localStorage.getItem(STORAGE_KEY); } catch (err) { raw = null; }
    if (raw) {
      try {
        var saved = JSON.parse(raw);
        var check = validateCandidate(saved);
        if (check.ok) { state.schedule = saved; restored = true; } else hadBad = true;
      } catch (err) { hadBad = true; }
    }
    if (!restored) {
      try {
        var demo = clone(window.Engine.demo());
        var checkDemo = validateCandidate(demo);
        if (!checkDemo.ok) throw new Error(checkDemo.error);
        state.schedule = demo;
      } catch (errDemo) {
        try {
          var blank = makeBlankSchedule();
          var checkBlank = validateCandidate(blank);
          if (!checkBlank.ok) throw new Error(checkBlank.error);
          state.schedule = blank;
        } catch (errBlank) {
          showFatal('Не удалось создать стартовое расписание: ' + errorMessage(errBlank));
          return false;
        }
      }
    }
    state.live = true;
    state.simMs = Date.now();
    state.undoStack = [];
    state.redoStack = [];
    state.savedAt = null;
    state.saveOk = true;
    saveLocal();
    state.startupNotice = hadBad ? 'Сохранённое расписание не прошло проверку — открыт стартовый шаблон.' : '';
    return true;
  }

  function init() {
    cacheDom();
    if (!checkDependencies()) return;
    if (!loadInitial()) return;
    bindEvents();
    renderAll();
    armClock();
    if (state.startupNotice) {
      showToast(state.startupNotice, 'error');
      state.startupNotice = '';
    }
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
