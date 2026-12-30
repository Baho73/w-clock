(function (global) {
  "use strict";

  /*
   * W-Clock schedule engine (browser classic script, no imports, no network).
   *
   * Public API: global.Engine = { demo(), validate(obj), resolve(obj, isoDate), preview(obj, ms) }.
   * All dates stored in a schedule are interpreted in obj.timeZone. preview() always works in
   * Moscow time (UTC+3, no DST in the prototype range 2020..2099).
   */

  var MINUTES_PER_DAY = 1440;
  var MINUTES_PER_WEEK = 10080;
  var SUPPORTED_MIN_YEAR = 2020;
  var SUPPORTED_MAX_YEAR = 2099;
  var MOSCOW_OFFSET = 180;
  var ZONE_OFFSETS = { "UTC": 0, "Europe/Moscow": 180, "Asia/Shanghai": 480 };
  var COUNTRIES = ["CN", "RU", "NONE"];
  var WEEKDAY_NAMES = ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"];

  var REASON_EXCEPTION = "Исключение";
  var REASON_HOLIDAY = "Праздник";
  var REASON_WORKDAY = "Рабочий перенос";
  var REASON_ORDINARY = "Обычный день";

  var TOP_KEYS = ["type", "version", "name", "color", "enabled", "countdown", "timeZone", "calendar", "week", "holiday", "workday", "exceptions"];
  var CALENDAR_KEYS = ["country", "years", "holidays", "workdays", "useWorkdays"];
  var EXCEPTION_KEYS = ["from", "to", "intervals"];

  // Fallback CN calendar for 2026–2027 (official State Council arrangements).
  // In a browser demo() copies the live Calendars.CN (calendars.js); this embedded copy
  // keeps Engine usable standalone (Node tests) when Calendars is not loaded.
  var CN_FALLBACK_YEARS = [2026, 2027];
  var CN_FALLBACK_HOLIDAYS = [
    // 2026: 国办发明电〔2025〕7号 — 33 даты.
    "2026-01-01", "2026-01-02", "2026-01-03",
    "2026-02-15", "2026-02-16", "2026-02-17", "2026-02-18", "2026-02-19",
    "2026-02-20", "2026-02-21", "2026-02-22", "2026-02-23",
    "2026-04-04", "2026-04-05", "2026-04-06",
    "2026-05-01", "2026-05-02", "2026-05-03", "2026-05-04", "2026-05-05",
    "2026-06-19", "2026-06-20", "2026-06-21",
    "2026-09-25", "2026-09-26", "2026-09-27",
    "2026-10-01", "2026-10-02", "2026-10-03", "2026-10-04", "2026-10-05", "2026-10-06", "2026-10-07",
    // 2027: 国办发明电〔2026〕10号 — 29 дат.
    "2027-01-01", "2027-01-02", "2027-01-03",
    "2027-02-05", "2027-02-06", "2027-02-07", "2027-02-08", "2027-02-09",
    "2027-02-10", "2027-02-11", "2027-02-12", "2027-02-13",
    "2027-04-03", "2027-04-04", "2027-04-05",
    "2027-05-01", "2027-05-02", "2027-05-03", "2027-05-04", "2027-05-05",
    "2027-06-09",
    "2027-09-15",
    "2027-10-01", "2027-10-02", "2027-10-03", "2027-10-04", "2027-10-05", "2027-10-06", "2027-10-07"
  ];
  var CN_FALLBACK_WORKDAYS = [
    "2026-01-04", "2026-02-14", "2026-02-28", "2026-05-09", "2026-09-20", "2026-10-10",
    "2027-01-31", "2027-02-14", "2027-05-08", "2027-09-26", "2027-10-09"
  ];

  function fail(path, message) {
    throw new Error(path ? path + ": " + message : message);
  }

  function hasOwn(obj, key) {
    return Object.prototype.hasOwnProperty.call(obj, key);
  }

  function isObject(value) {
    return value !== null && typeof value === "object" && !Array.isArray(value);
  }

  function mod(a, n) {
    return ((a % n) + n) % n;
  }

  function cloneIntervals(list) {
    var out = [];
    for (var i = 0; i < list.length; i++) out.push([list[i][0], list[i][1]]);
    return out;
  }

  // ---- Gregorian civil-date arithmetic (no Date, no host time zone) -------------------------

  function isLeapYear(year) {
    return year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
  }

  function daysInMonth(year, month) {
    if (month === 2) return isLeapYear(year) ? 29 : 28;
    if (month === 4 || month === 6 || month === 9 || month === 11) return 30;
    return 31;
  }

  // Days since 1970-01-01 (Howard Hinnant's civil calendar algorithms).
  function daysFromCivil(year, month, day) {
    var y = year - (month <= 2 ? 1 : 0);
    var era = Math.floor(y / 400);
    var yoe = y - era * 400;
    var mp = (month + 9) % 12;
    var doy = Math.floor((153 * mp + 2) / 5) + day - 1;
    var doe = yoe * 365 + Math.floor(yoe / 4) - Math.floor(yoe / 100) + doy;
    return era * 146097 + doe - 719468;
  }

  function civilFromDays(ordinal) {
    var z = ordinal + 719468;
    var era = Math.floor(z / 146097);
    var doe = z - era * 146097;
    var yoe = Math.floor((doe - Math.floor(doe / 1460) + Math.floor(doe / 36524) - Math.floor(doe / 146096)) / 365);
    var year = yoe + era * 400;
    var doy = doe - (365 * yoe + Math.floor(yoe / 4) - Math.floor(yoe / 100));
    var mp = Math.floor((5 * doy + 2) / 153);
    var day = doy - Math.floor((153 * mp + 2) / 5) + 1;
    var month = mp + (mp < 10 ? 3 : -9);
    year += (month <= 2 ? 1 : 0);
    return { year: year, month: month, day: day };
  }

  function padNumber(value, width) {
    var s = String(value);
    while (s.length < width) s = "0" + s;
    return s;
  }

  function isoFromOrdinal(ordinal) {
    var c = civilFromDays(ordinal);
    return padNumber(c.year, 4) + "-" + padNumber(c.month, 2) + "-" + padNumber(c.day, 2);
  }

  // Monday = 0 ... Sunday = 6. 1970-01-01 (ordinal 0) was Thursday (3).
  function weekdayFromOrdinal(ordinal) {
    return mod(ordinal + 3, 7);
  }

  function parseISODate(value, path) {
    if (typeof value !== "string") fail(path, "ожидается строка даты ISO в формате YYYY-MM-DD");
    var m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
    if (!m) fail(path, "дата должна иметь формат YYYY-MM-DD");
    var year = Number(m[1]);
    var month = Number(m[2]);
    var day = Number(m[3]);
    if (month < 1 || month > 12) fail(path, "несуществующий месяц в дате " + value);
    if (day < 1 || day > daysInMonth(year, month)) fail(path, "несуществующая дата " + value);
    return { year: year, month: month, day: day, ordinal: daysFromCivil(year, month, day) };
  }

  function requireSupportedYear(parsed, path) {
    if (parsed.year < SUPPORTED_MIN_YEAR || parsed.year > SUPPORTED_MAX_YEAR) {
      fail(path, "год вне поддерживаемого диапазона 2020–2099");
    }
  }

  // ---- Validation --------------------------------------------------------------------------

  function checkExactKeys(value, path, keys) {
    if (!isObject(value)) fail(path, "должен быть объектом");
    var i;
    for (i = 0; i < keys.length; i++) {
      if (!hasOwn(value, keys[i])) fail(path, "нет обязательного поля \"" + keys[i] + "\"");
    }
    var actual = Object.keys(value);
    for (i = 0; i < actual.length; i++) {
      if (keys.indexOf(actual[i]) === -1) fail(path, "неизвестное поле \"" + actual[i] + "\"");
    }
  }

  function checkBoolean(value, path) {
    if (typeof value !== "boolean") fail(path, "ожидается логическое значение true или false");
  }

  function checkIntervals(value, path) {
    if (!Array.isArray(value)) fail(path, "должен быть массивом интервалов");
    var previousEnd = -1;
    for (var i = 0; i < value.length; i++) {
      var at = path + "[" + i + "]";
      var pair = value[i];
      if (!Array.isArray(pair) || pair.length !== 2) fail(at, "интервал должен быть парой [начало, конец]");
      var start = pair[0];
      var end = pair[1];
      if (typeof start !== "number" || !Number.isFinite(start) || !Number.isInteger(start)) {
        fail(at + "[0]", "начало интервала должно быть целым числом минут");
      }
      if (typeof end !== "number" || !Number.isFinite(end) || !Number.isInteger(end)) {
        fail(at + "[1]", "конец интервала должен быть целым числом минут");
      }
      if (start < 0 || start > MINUTES_PER_DAY) fail(at + "[0]", "начало интервала вне диапазона 0..1440");
      if (end < 0 || end > MINUTES_PER_DAY) fail(at + "[1]", "конец интервала вне диапазона 0..1440");
      if (start >= end) fail(at, "начало интервала должно быть меньше конца (интервал полуоткрытый [начало, конец))");
      if (i > 0 && start < previousEnd) {
        fail(at, "интервалы должны идти по возрастанию и не пересекаться (смежные допустимы)");
      }
      previousEnd = end;
    }
  }

  function checkYearArray(value) {
    if (!Array.isArray(value)) fail("calendar.years", "должен быть массивом целых лет");
    var seen = Object.create(null);
    for (var i = 0; i < value.length; i++) {
      var year = value[i];
      var at = "calendar.years[" + i + "]";
      if (typeof year !== "number" || !Number.isFinite(year) || !Number.isInteger(year)) {
        fail(at, "год должен быть целым числом");
      }
      if (year < SUPPORTED_MIN_YEAR || year > SUPPORTED_MAX_YEAR) {
        fail(at, "год вне поддерживаемого диапазона 2020–2099");
      }
      if (seen[year]) fail(at, "год " + year + " повторяется");
      seen[year] = true;
    }
    return seen;
  }

  function checkCalendarDateList(value, path, coveredYears) {
    if (!Array.isArray(value)) fail(path, "должен быть массивом дат ISO YYYY-MM-DD");
    var seen = Object.create(null);
    for (var i = 0; i < value.length; i++) {
      var at = path + "[" + i + "]";
      var parsed = parseISODate(value[i], at);
      requireSupportedYear(parsed, at);
      if (seen[value[i]]) fail(at, "дата " + value[i] + " повторяется");
      seen[value[i]] = true;
      if (!coveredYears[parsed.year]) {
        fail(at, "дата " + value[i] + " не входит в годы покрытия calendar.years");
      }
    }
  }

  function validate(obj) {
    checkExactKeys(obj, "расписание", TOP_KEYS);

    if (obj.type !== "w-clock.schedule") fail("type", "ожидается \"w-clock.schedule\"");
    if (obj.version !== 1) fail("version", "ожидается 1");
    if (typeof obj.name !== "string" || obj.name.trim() === "") {
      fail("name", "ожидается непустая строка");
    }
    if (typeof obj.color !== "string" || !/^#[0-9A-Fa-f]{6}$/.test(obj.color)) {
      fail("color", "ожидается цвет #RRGGBB");
    }
    checkBoolean(obj.enabled, "enabled");
    checkBoolean(obj.countdown, "countdown");
    if (!hasOwn(ZONE_OFFSETS, obj.timeZone) || !["UTC", "Europe/Moscow", "Asia/Shanghai"].includes(obj.timeZone)) {
      fail("timeZone", "ожидается UTC, Europe/Moscow или Asia/Shanghai");
    }

    checkExactKeys(obj.calendar, "calendar", CALENDAR_KEYS);
    if (COUNTRIES.indexOf(obj.calendar.country) === -1) fail("calendar.country", "ожидается CN, RU или NONE");
    var coveredYears = checkYearArray(obj.calendar.years);
    checkCalendarDateList(obj.calendar.holidays, "calendar.holidays", coveredYears);
    checkCalendarDateList(obj.calendar.workdays, "calendar.workdays", coveredYears);
    checkBoolean(obj.calendar.useWorkdays, "calendar.useWorkdays");

    if (!Array.isArray(obj.week) || obj.week.length !== 7) {
      fail("week", "должно быть ровно 7 дней, начиная с понедельника");
    }
    for (var d = 0; d < 7; d++) {
      checkIntervals(obj.week[d], "week[" + d + "] (" + WEEKDAY_NAMES[d] + ")");
    }
    checkIntervals(obj.holiday, "holiday");
    checkIntervals(obj.workday, "workday");

    if (!Array.isArray(obj.exceptions)) fail("exceptions", "должен быть массивом периодов");
    var spans = [];
    for (var i = 0; i < obj.exceptions.length; i++) {
      var at = "exceptions[" + i + "]";
      var ex = obj.exceptions[i];
      checkExactKeys(ex, at, EXCEPTION_KEYS);
      var from = parseISODate(ex.from, at + ".from");
      var to = parseISODate(ex.to, at + ".to");
      requireSupportedYear(from, at + ".from");
      requireSupportedYear(to, at + ".to");
      if (from.ordinal > to.ordinal) fail(at, "from не может быть позже to");
      checkIntervals(ex.intervals, at + ".intervals");
      spans.push({ fromOrdinal: from.ordinal, toOrdinal: to.ordinal, from: ex.from, to: ex.to });
    }
    spans.sort(function (a, b) {
      return a.fromOrdinal - b.fromOrdinal || a.toOrdinal - b.toOrdinal;
    });
    var furthest = null;
    for (var j = 0; j < spans.length; j++) {
      if (furthest && spans[j].fromOrdinal <= furthest.toOrdinal) {
        fail("exceptions", "периоды " + furthest.from + ".." + furthest.to + " и " + spans[j].from + ".." + spans[j].to +
          " пересекаются (границы включительно)");
      }
      if (!furthest || spans[j].toOrdinal > furthest.toOrdinal) furthest = spans[j];
    }

    return obj;
  }

  // ---- Rule resolution ---------------------------------------------------------------------

  function buildContext(obj) {
    var cal = obj.calendar;
    var holidayOrds = new Set();
    var workdayOrds = new Set();
    var i;
    for (i = 0; i < cal.holidays.length; i++) holidayOrds.add(parseISODate(cal.holidays[i], "calendar.holidays").ordinal);
    for (i = 0; i < cal.workdays.length; i++) workdayOrds.add(parseISODate(cal.workdays[i], "calendar.workdays").ordinal);
    var exceptions = [];
    for (i = 0; i < obj.exceptions.length; i++) {
      var ex = obj.exceptions[i];
      exceptions.push({
        fromOrdinal: parseISODate(ex.from, "exceptions.from").ordinal,
        toOrdinal: parseISODate(ex.to, "exceptions.to").ordinal,
        intervals: ex.intervals
      });
    }
    exceptions.sort(function (a, b) { return a.fromOrdinal - b.fromOrdinal; });

    var maxSpecialOrdinal = -Infinity;
    for (var h of holidayOrds) if (h > maxSpecialOrdinal) maxSpecialOrdinal = h;
    if (cal.useWorkdays) for (var w of workdayOrds) if (w > maxSpecialOrdinal) maxSpecialOrdinal = w;
    for (i = 0; i < exceptions.length; i++) if (exceptions[i].toOrdinal > maxSpecialOrdinal) maxSpecialOrdinal = exceptions[i].toOrdinal;

    var years = new Set(cal.years);
    var sortedYears = cal.years.slice().sort(function (a, b) { return a - b; });
    // Country NONE with empty years means "no calendar chosen": there is no coverage to miss.
    var coverageMuted = cal.country === "NONE" && cal.years.length === 0;
    return {
      holidayOrds: holidayOrds,
      workdayOrds: workdayOrds,
      exceptions: exceptions,
      useWorkdays: cal.useWorkdays,
      week: obj.week,
      holiday: obj.holiday,
      workday: obj.workday,
      years: years,
      sortedYears: sortedYears,
      maxSpecialOrdinal: maxSpecialOrdinal,
      coverageMuted: coverageMuted
    };
  }

  function exceptionAt(ctx, ordinal) {
    var lo = 0;
    var hi = ctx.exceptions.length - 1;
    while (lo <= hi) {
      var mid = (lo + hi) >> 1;
      var ex = ctx.exceptions[mid];
      if (ordinal < ex.fromOrdinal) hi = mid - 1;
      else if (ordinal > ex.toOrdinal) lo = mid + 1;
      else return ex;
    }
    return null;
  }

  function ruleAt(ctx, ordinal) {
    var ex = exceptionAt(ctx, ordinal);
    if (ex) return { intervals: ex.intervals, reason: REASON_EXCEPTION };
    if (ctx.holidayOrds.has(ordinal)) return { intervals: ctx.holiday, reason: REASON_HOLIDAY };
    if (ctx.useWorkdays && ctx.workdayOrds.has(ordinal)) return { intervals: ctx.workday, reason: REASON_WORKDAY };
    return { intervals: ctx.week[weekdayFromOrdinal(ordinal)], reason: REASON_ORDINARY };
  }

  function containsMinute(intervals, minute) {
    for (var i = 0; i < intervals.length; i++) {
      if (minute >= intervals[i][0] && minute < intervals[i][1]) return true;
    }
    return false;
  }

  // ---- Warnings -----------------------------------------------------------------------------

  function formatWarning(missingYears, coveredYears, outOfRangeYears) {
    var parts = [];
    var missing = Array.from(new Set(missingYears)).sort(function (a, b) { return a - b; });
    if (missing.length) {
      var covered = Array.from(new Set(coveredYears)).sort(function (a, b) { return a - b; });
      parts.push((missing.length === 1 ? "Год " : "Годы ") + missing.join(", ") + " вне покрытия календаря (" +
        (covered.length ? "покрыты: " + covered.join(", ") : "покрытых лет нет") + ").");
    }
    var bad = Array.from(new Set(outOfRangeYears)).sort(function (a, b) { return a - b; });
    if (bad.length) {
      parts.push((bad.length === 1 ? "Год " : "Годы ") + bad.join(", ") +
        " вне поддерживаемого диапазона 2020–2099.");
    }
    return parts.join(" ");
  }

  function warningForYear(year, ctx) {
    var missing = (ctx.coverageMuted || ctx.years.has(year)) ? [] : [year];
    var bad = (year < SUPPORTED_MIN_YEAR || year > SUPPORTED_MAX_YEAR) ? [year] : [];
    return formatWarning(missing, ctx.sortedYears, bad);
  }

  // ---- resolve ------------------------------------------------------------------------------

  function resolve(obj, isoDate) {
    validate(obj);
    var parsed = parseISODate(isoDate, "isoDate");
    var ctx = buildContext(obj);
    var rule = ruleAt(ctx, parsed.ordinal);
    return {
      intervals: cloneIntervals(rule.intervals),
      reason: rule.reason,
      warning: warningForYear(parsed.year, ctx)
    };
  }

  // ---- preview ------------------------------------------------------------------------------

  function isActiveAtUtcMinute(ctx, offset, utcMinute) {
    var localOrdinal = Math.floor((utcMinute + offset) / MINUTES_PER_DAY);
    var localMinute = mod(utcMinute + offset, MINUTES_PER_DAY);
    return containsMinute(ruleAt(ctx, localOrdinal).intervals, localMinute);
  }

  // Minutes to the nearest future minute where the active state flips, or null if it never does.
  // The search looks through all future dated rules and then through one full weekly cycle.
  function minutesUntilChange(ctx, offset, currentUtcMinute, activeNow) {
    var currentOrdinal = Math.floor((currentUtcMinute + offset) / MINUTES_PER_DAY);
    var horizon = Math.max(currentOrdinal + 8, ctx.maxSpecialOrdinal + 8);
    var lastCandidate = null;

    for (var ordinal = currentOrdinal; ordinal <= horizon; ordinal++) {
      var intervals = ruleAt(ctx, ordinal).intervals;
      for (var i = 0; i < intervals.length; i++) {
        var startUtc = ordinal * MINUTES_PER_DAY - offset + intervals[i][0];
        var endUtc = ordinal * MINUTES_PER_DAY - offset + intervals[i][1];
        var candidates = [startUtc, endUtc];
        for (var c = 0; c < 2; c++) {
          var candidate = candidates[c];
          if (candidate <= currentUtcMinute || candidate === lastCandidate) continue;
          lastCandidate = candidate;
          if (isActiveAtUtcMinute(ctx, offset, candidate) !== activeNow) {
            return candidate - currentUtcMinute;
          }
        }
      }
    }
    return null;
  }

  function preview(obj, ms) {
    validate(obj);
    if (typeof ms !== "number" || !Number.isFinite(ms) || !Number.isSafeInteger(ms)) {
      fail("ms", "ожидается целое число миллисекунд Unix");
    }

    var offset = ZONE_OFFSETS[obj.timeZone];
    var utcMinute = Math.floor(ms / 60000);
    var moscowLocalMinute = utcMinute + MOSCOW_OFFSET;
    var moscowOrdinal = Math.floor(moscowLocalMinute / MINUTES_PER_DAY);
    var moscowWeekday = weekdayFromOrdinal(moscowOrdinal);
    var minute = moscowWeekday * MINUTES_PER_DAY + mod(moscowLocalMinute, MINUTES_PER_DAY);
    var weekStartUtc = (moscowOrdinal - moscowWeekday) * MINUTES_PER_DAY - MOSCOW_OFFSET;
    var weekEndUtc = weekStartUtc + MINUTES_PER_WEEK;

    var ctx = buildContext(obj);

    // Moscow week contains up to 8 local dates (the schedule zone may be shifted by 3 or 5 hours).
    var firstLocalOrdinal = Math.floor((weekStartUtc + offset) / MINUTES_PER_DAY);
    var lastLocalOrdinal = Math.floor((weekEndUtc - 1 + offset) / MINUTES_PER_DAY);

    var segments = [];
    var touchedYears = [];
    var badYears = [];
    for (var ordinal = firstLocalOrdinal; ordinal <= lastLocalOrdinal; ordinal++) {
      var localDate = civilFromDays(ordinal);
      touchedYears.push(localDate.year);
      if (localDate.year < SUPPORTED_MIN_YEAR || localDate.year > SUPPORTED_MAX_YEAR) badYears.push(localDate.year);

      var intervals = ruleAt(ctx, ordinal).intervals;
      for (var i = 0; i < intervals.length; i++) {
        var a = ordinal * MINUTES_PER_DAY - offset + intervals[i][0] - weekStartUtc;
        var b = ordinal * MINUTES_PER_DAY - offset + intervals[i][1] - weekStartUtc;
        if (a < 0) a = 0;
        if (b > MINUTES_PER_WEEK) b = MINUTES_PER_WEEK;
        if (a >= b) continue;
        if (segments.length && segments[segments.length - 1][1] === a) {
          segments[segments.length - 1][1] = b;
        } else {
          segments.push([a, b]);
        }
      }
    }

    var currentLocalOrdinal = Math.floor((utcMinute + offset) / MINUTES_PER_DAY);
    var currentLocalMinute = mod(utcMinute + offset, MINUTES_PER_DAY);
    var currentRule = ruleAt(ctx, currentLocalOrdinal);
    var active = containsMinute(currentRule.intervals, currentLocalMinute);
    var until = minutesUntilChange(ctx, offset, utcMinute, active);
    var missing = [];
    for (var y = 0; y < touchedYears.length; y++) {
      if (!ctx.coverageMuted && !ctx.years.has(touchedYears[y])) missing.push(touchedYears[y]);
    }

    return {
      segments: segments,
      minute: minute,
      active: active,
      until: until,
      reason: currentRule.reason,
      warning: formatWarning(missing, ctx.sortedYears, badYears)
    };
  }

  // ---- demo ---------------------------------------------------------------------------------

  function weekdayIntervals() {
    return [[0, 60], [240, 360], [600, 1440]];
  }

  // Calendars.CN is authoritative in a browser. Copy it on every demo() call (no shared
  // arrays); the embedded 2026–2027 copy is only a standalone fallback for tests/Node.
  function demoCalendar() {
    var source = global.Calendars && global.Calendars.CN;
    if (source && Array.isArray(source.years) && Array.isArray(source.holidays) && Array.isArray(source.workdays)) {
      return {
        country: "CN",
        years: source.years.slice(),
        holidays: source.holidays.slice(),
        workdays: source.workdays.slice(),
        useWorkdays: false
      };
    }
    return {
      country: "CN",
      years: CN_FALLBACK_YEARS.slice(),
      holidays: CN_FALLBACK_HOLIDAYS.slice(),
      workdays: CN_FALLBACK_WORKDAYS.slice(),
      useWorkdays: false
    };
  }

  function demo() {
    return {
      type: "w-clock.schedule",
      version: 1,
      name: "DeepSeek −50%",
      color: "#328260",
      enabled: true,
      countdown: true,
      timeZone: "UTC",
      calendar: demoCalendar(),
      week: [
        weekdayIntervals(), weekdayIntervals(), weekdayIntervals(), weekdayIntervals(), weekdayIntervals(),
        [[0, 1440]], [[0, 1440]]
      ],
      holiday: [[0, 1440]],
      workday: weekdayIntervals(),
      exceptions: []
    };
  }

  var Engine = {
    demo: demo,
    validate: validate,
    resolve: resolve,
    preview: preview
  };

  global.Engine = Engine;
  if (typeof module !== "undefined" && module.exports) module.exports = Engine;
})(typeof window !== "undefined" ? window : globalThis);
