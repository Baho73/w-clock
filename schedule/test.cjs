"use strict";

// Автономные тесты контракта Engine. Нужны только engine.js, schema.json и Node.
// calendars.js, DOM и сеть не используются.

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const ENGINE_SOURCE = fs.readFileSync(path.join(__dirname, "engine.js"), "utf8");
const SCHEMA = JSON.parse(fs.readFileSync(path.join(__dirname, "schema.json"), "utf8"));

function loadWindowEngine() {
  const sandbox = { window: {} };
  vm.createContext(sandbox);
  vm.runInContext(ENGINE_SOURCE, sandbox, { filename: "engine.js" });
  return sandbox.window.Engine;
}

// Загружен как обычный CommonJS-модуль (сам engine.js — классический скрипт без импортов).
const Engine = require(path.join(__dirname, "engine.js"));

function base(overrides) {
  return Object.assign({
    type: "w-clock.schedule",
    version: 1,
    name: "Тест",
    color: "#112233",
    enabled: true,
    countdown: false,
    timeZone: "Europe/Moscow",
    calendar: { country: "NONE", years: [2026], holidays: [], workdays: [], useWorkdays: false },
    week: [[], [], [], [], [], [], []],
    holiday: [],
    workday: [],
    exceptions: []
  }, overrides || {});
}

function layers(useWorkdays) {
  return base({
    calendar: {
      country: "NONE",
      years: [2026],
      holidays: ["2026-01-01"],
      workdays: ["2026-01-03", "2026-01-04"],
      useWorkdays: useWorkdays !== false
    },
    week: [[[10, 20]], [[20, 30]], [[30, 40]], [[40, 50]], [[50, 60]], [[60, 70]], [[70, 80]]],
    holiday: [[100, 200]],
    workday: [[300, 400]],
    exceptions: [
      { from: "2026-01-02", to: "2026-01-03", intervals: [[500, 600]] },
      { from: "2026-01-05", to: "2026-01-05", intervals: [] }
    ]
  });
}

function oneHour(tz) {
  return base({ timeZone: tz, week: [[[0, 60]], [], [], [], [], [], []] });
}

function rejects(schedule, re) {
  assert.throws(function () { Engine.validate(schedule); }, re);
}

// ---------------------------------------------------------------------------------------------
// Загрузка и публичный вид API

test("API: классический скрипт выставляет window.Engine из четырёх функций", function () {
  const windowEngine = loadWindowEngine();
  assert.deepEqual(Object.keys(windowEngine).sort(), ["demo", "preview", "resolve", "validate"]);
  for (const name of Object.keys(windowEngine)) assert.equal(typeof windowEngine[name], "function");
  assert.doesNotThrow(function () { windowEngine.validate(windowEngine.demo()); });
  assert.ok(!/^\s*(?:import|export)\b/m.test(ENGINE_SOURCE), "engine.js не должен быть ES-модулем");
});

test("demo(): валидный DeepSeek −50%, каждый вызов — свежие массивы", function () {
  const a = Engine.demo();
  assert.equal(Engine.validate(a), a);
  assert.equal(a.type, "w-clock.schedule");
  assert.equal(a.version, 1);
  assert.equal(a.name, "DeepSeek \u221250%");
  assert.equal(a.color, "#328260");
  assert.equal(a.enabled, true);
  assert.equal(a.countdown, true);
  assert.equal(a.timeZone, "UTC");
  assert.equal(a.calendar.country, "CN");
  assert.deepEqual(a.calendar.years, [2026, 2027]);
  assert.equal(a.calendar.useWorkdays, false);
  assert.equal(a.calendar.holidays.length, 62);
  assert.equal(a.calendar.workdays.length, 11);
  assert.equal(new Set(a.calendar.holidays).size, 62);
  assert.equal(new Set(a.calendar.workdays).size, 11);
  assert.ok(a.calendar.holidays.includes("2026-01-01"));
  assert.ok(a.calendar.holidays.includes("2026-02-23"));
  assert.ok(a.calendar.holidays.includes("2026-10-07"));
  assert.ok(a.calendar.holidays.includes("2027-02-05"));
  assert.ok(a.calendar.holidays.includes("2027-10-07"));
  assert.ok(a.calendar.workdays.includes("2026-01-04"));
  assert.ok(a.calendar.workdays.includes("2026-10-10"));
  assert.ok(a.calendar.workdays.includes("2027-01-31"));
  assert.ok(a.calendar.workdays.includes("2027-10-09"));
  for (let d = 0; d < 5; d++) assert.deepEqual(a.week[d], [[0, 60], [240, 360], [600, 1440]]);
  assert.deepEqual(a.week[5], [[0, 1440]]);
  assert.deepEqual(a.week[6], [[0, 1440]]);
  assert.deepEqual(a.holiday, [[0, 1440]]);
  assert.deepEqual(a.workday, [[0, 60], [240, 360], [600, 1440]]);
  assert.deepEqual(a.exceptions, []);

  a.week[0][0][0] = 999;
  a.week[5][0][1] = 0;
  a.calendar.holidays.push("2026-12-31");
  a.calendar.years.push(2027);
  a.exceptions.push({ from: "2026-01-01", to: "2026-01-01", intervals: [] });
  a.workday.pop();
  assert.throws(function () { Engine.validate(a); }, "испорченная копия не должна проходить validate");

  const b = Engine.demo();
  assert.equal(b.week[0][0][0], 0);
  assert.deepEqual(b.week[5], [[0, 1440]]);
  assert.equal(b.calendar.holidays.length, 62);
  assert.equal(b.calendar.workdays.length, 11);
  assert.deepEqual(b.calendar.years, [2026, 2027]);
  assert.deepEqual(b.exceptions, []);
  assert.deepEqual(b.workday, [[0, 60], [240, 360], [600, 1440]]);
  assert.notEqual(a.week, b.week);
  assert.notEqual(a.calendar, b.calendar);
  assert.doesNotThrow(function () { Engine.validate(b); });
});

test("demo(): китайские праздники, выходные и переносы", function () {
  const d = Engine.demo();
  const holidayDates = ["2026-01-01", "2026-01-02", "2026-01-03", "2026-02-16", "2026-02-23",
    "2026-04-06", "2026-05-01", "2026-06-19", "2026-09-25", "2026-10-01", "2026-10-07"];
  for (const date of holidayDates) {
    const r = Engine.resolve(d, date);
    assert.deepEqual(r.intervals, [[0, 1440]], date + " — праздник весь день");
    assert.equal(r.reason, "Праздник", date);
    assert.equal(r.warning, "", date);
  }

  const employeeWeekday = [[0, 60], [240, 360], [600, 1440]];
  for (const date of ["2026-01-05", "2026-01-06", "2026-01-09"]) {
    const r = Engine.resolve(d, date);
    assert.deepEqual(r.intervals, employeeWeekday);
    assert.equal(r.reason, "Обычный день");
    assert.equal(r.warning, "");
  }
  for (const date of ["2026-01-10", "2026-01-11", "2026-03-07", "2026-03-08"]) {
    const r = Engine.resolve(d, date);
    assert.deepEqual(r.intervals, [[0, 1440]], date + " — выходной по неделе, весь день");
    assert.equal(r.reason, "Обычный день");
  }
  // Перенесённые рабочие субботы/воскресенья игнорируются: useWorkdays=false.
  for (const date of ["2026-01-04", "2026-02-14", "2026-02-28", "2026-05-09", "2026-09-20", "2026-10-10"]) {
    const r = Engine.resolve(d, date);
    assert.deepEqual(r.intervals, [[0, 1440]], date + " — обычный выходной, перенос игнорируется");
    assert.equal(r.reason, "Обычный день");
  }

  const withWorkdays = JSON.parse(JSON.stringify(d));
  withWorkdays.calendar.useWorkdays = true;
  Engine.validate(withWorkdays);
  for (const date of ["2026-01-04", "2026-02-14", "2026-02-28", "2026-05-09", "2026-09-20", "2026-10-10"]) {
    const r = Engine.resolve(withWorkdays, date);
    assert.deepEqual(r.intervals, employeeWeekday, date + " — перенос стал рабочим");
    assert.equal(r.reason, "Рабочий перенос");
  }
  // Праздник и здесь старше переноса (2026-01-01 не в workdays, но приоритет проверяется отдельно).
  assert.equal(Engine.resolve(withWorkdays, "2026-01-01").reason, "Праздник");

  // 2027 — второй покрытый год полного CN-календаря.
  for (const date of ["2027-01-01", "2027-02-05", "2027-02-13", "2027-04-05", "2027-05-04",
    "2027-06-09", "2027-09-15", "2027-10-07"]) {
    const r = Engine.resolve(d, date);
    assert.deepEqual(r.intervals, [[0, 1440]], date + " — праздник 2027 весь день");
    assert.equal(r.reason, "Праздник", date);
    assert.equal(r.warning, "", date);
  }
  assert.deepEqual(Engine.resolve(d, "2027-01-04").intervals, employeeWeekday);
  assert.equal(Engine.resolve(d, "2027-01-04").reason, "Обычный день");
  assert.deepEqual(Engine.resolve(d, "2027-01-09").intervals, [[0, 1440]]);
  assert.equal(Engine.resolve(d, "2027-01-09").reason, "Обычный день");
  for (const date of ["2027-01-31", "2027-02-14", "2027-05-08", "2027-09-26", "2027-10-09"]) {
    assert.deepEqual(Engine.resolve(d, date).intervals, [[0, 1440]], date + " — перенос игнорируется");
    assert.equal(Engine.resolve(d, date).reason, "Обычный день");
    assert.equal(Engine.resolve(withWorkdays, date).reason, "Рабочий перенос", date);
    assert.deepEqual(Engine.resolve(withWorkdays, date).intervals, employeeWeekday, date);
  }

  // Календарь в браузере — авторитетный Calendars.CN: demo() копирует именно его (на 2026–2027).
  const sourceCN = {
    years: [2026, 2027],
    holidays: ["2026-12-31", "2027-01-01"],
    workdays: ["2026-06-01", "2027-02-14"]
  };
  const sandbox = { window: { Calendars: { CN: sourceCN } } };
  vm.createContext(sandbox);
  vm.runInContext(ENGINE_SOURCE, sandbox, { filename: "engine.js" });
  const we = sandbox.window.Engine;
  const fromCalendars = we.demo();
  assert.deepEqual(JSON.parse(JSON.stringify(fromCalendars.calendar)), {
    country: "CN",
    years: [2026, 2027],
    holidays: ["2026-12-31", "2027-01-01"],
    workdays: ["2026-06-01", "2027-02-14"],
    useWorkdays: false
  });
  assert.equal(we.validate(fromCalendars), fromCalendars);
  assert.notEqual(fromCalendars.calendar.years, sourceCN.years);
  assert.notEqual(fromCalendars.calendar.holidays, sourceCN.holidays);
  assert.notEqual(fromCalendars.calendar.workdays, sourceCN.workdays);

  sourceCN.years.push(2028);
  sourceCN.holidays.push("2027-12-31");
  sourceCN.workdays.length = 0;
  assert.deepEqual(fromCalendars.calendar.years, [2026, 2027], "demo-снимок не зависит от последующих правок Calendars.CN");
  assert.deepEqual(fromCalendars.calendar.holidays, ["2026-12-31", "2027-01-01"]);
  assert.deepEqual(fromCalendars.calendar.workdays, ["2026-06-01", "2027-02-14"]);

  const second = we.demo(); // demo читает Calendars.CN заново на каждом вызове
  assert.deepEqual(second.calendar.years, [2026, 2027, 2028]);
  assert.deepEqual(second.calendar.workdays, []);
  assert.equal(we.validate(second), second);
  second.calendar.holidays.push("2028-01-01");
  assert.deepEqual(sourceCN.holidays, ["2026-12-31", "2027-01-01", "2027-12-31"]);

  // В Node без Calendars (независимые тесты) demo() использует встроенный fallback CN 2026–2027.
  assert.equal(typeof globalThis.Calendars, "undefined");
  const fallback = Engine.demo();
  assert.deepEqual(fallback.calendar.years, [2026, 2027]);
  assert.equal(fallback.calendar.holidays.length, 62);
  assert.equal(fallback.calendar.workdays.length, 11);
  assert.ok(fallback.calendar.holidays.includes("2027-10-07"));
});

// ---------------------------------------------------------------------------------------------
// Строгая валидация: поля, типы, интервалы, даты, покрытие, исключения

test("validate: пропуски, неизвестные поля и неверные типы", function () {
  for (const value of [null, [], "x", 4, undefined]) {
    assert.throws(function () { Engine.validate(value); }, /объектом/);
  }

  let s = base(); s.extra = true;
  rejects(s, /неизвестное поле "extra"/);
  s = base(); delete s.enabled;
  rejects(s, /нет обязательного поля "enabled"/);
  s = base(); s.calendar.extra = 1;
  rejects(s, /calendar: неизвестное поле "extra"/);
  s = base(); delete s.calendar.useWorkdays;
  rejects(s, /calendar: нет обязательного поля "useWorkdays"/);
  s = base(); s.exceptions = [{ from: "2026-01-01", to: "2026-01-01", intervals: [], extra: 1 }];
  rejects(s, /неизвестное поле "extra"/);
  s = base(); s.exceptions = [{ from: "2026-01-01", to: "2026-01-01" }];
  rejects(s, /нет обязательного поля "intervals"/);
  s = base(); s.exceptions = [{ from: "2026-01-01", intervals: [] }];
  rejects(s, /нет обязательного поля "to"/);
  s = base(); s.calendar = null;
  rejects(s);

  const typeMutations = [
    function (x) { x.type = "w-clock.schedule2"; },
    function (x) { x.version = 2; },
    function (x) { x.version = "1"; },
    function (x) { x.version = 1.5; },
    function (x) { x.name = ""; },
    function (x) { x.name = "   "; },
    function (x) { x.name = 7; },
    function (x) { x.color = "328260"; },
    function (x) { x.color = "#12345"; },
    function (x) { x.color = "#1234567"; },
    function (x) { x.color = "#GGGGGG"; },
    function (x) { x.enabled = 1; },
    function (x) { x.enabled = "true"; },
    function (x) { x.countdown = "false"; },
    function (x) { x.timeZone = "GMT"; },
    function (x) { x.timeZone = "utc"; },
    function (x) { x.timeZone = "Europe/London"; },
    function (x) { x.calendar.country = "cn"; },
    function (x) { x.calendar.country = "US"; },
    function (x) { x.calendar.useWorkdays = 1; },
    function (x) { x.calendar.years = "2026"; },
    function (x) { x.calendar.years = [2026, 2026]; },
    function (x) { x.calendar.years = [2026.5]; },
    function (x) { x.calendar.years = [2019]; },
    function (x) { x.calendar.years = [2100]; },
    function (x) { x.calendar.years = [2026, "2027"]; },
    function (x) { x.calendar.holidays = "2026-01-01"; },
    function (x) { x.calendar.workdays = "2026-01-04"; },
    function (x) { x.week = []; },
    function (x) { x.week = [[], [], [], [], [], []]; },
    function (x) { x.week = [[], [], [], [], [], [], [], []]; },
    function (x) { x.week[0] = null; },
    function (x) { x.holiday = null; },
    function (x) { x.workday = "нет"; },
    function (x) { x.exceptions = null; },
    function (x) { x.exceptions = [null]; }
  ];
  for (const mutate of typeMutations) {
    const bad = base();
    mutate(bad);
    assert.throws(function () { Engine.validate(bad); }, "должно отвергаться: " + mutate.toString());
  }

  // Допустимые варианты цвета и неупорядоченные годы (порядок не задан контрактом).
  const fine = base();
  fine.color = "#abcdef";
  fine.calendar.years = [2027, 2024];
  assert.equal(Engine.validate(fine), fine);
  fine.color = "#ABCDEF";
  assert.equal(Engine.validate(fine), fine);
});

test("validate: интервалы — целые минуты 0..1440, [a,b), сортировка, без пересечений", function () {
  const badDays = [
    [[0]],
    [[0, 60, 120]],
    [["0", 60]],
    [[0, "60"]],
    [[0, 60.5]],
    [[NaN, 60]],
    [[Infinity, 60]],
    [[-1, 60]],
    [[0, 1441]],
    [[0, -1]],
    [[60, 60]],
    [[61, 60]],
    [[60, 120], [0, 60]],
    [[0, 100], [50, 120]],
    [[10, 50], [20, 40]],
    [[0, 60], [0, 60]],
    [[0, 1440], [0, 1]],
    [[0, 60], [60, 120], [59, 130]],
    [[0, 1], [2, 3], [1, 2]]
  ];
  for (const day of badDays) {
    rejects(base({ week: [day, [], [], [], [], [], []] }), "невалидный день недели: " + JSON.stringify(day));
    rejects(base({ holiday: day }), "невалидный holiday: " + JSON.stringify(day));
    rejects(base({ workday: day }), "невалидный workday: " + JSON.stringify(day));
    rejects(base({ exceptions: [{ from: "2026-01-01", to: "2026-01-01", intervals: day }] }),
      "невалидные интервалы исключения: " + JSON.stringify(day));
  }

  // Смежные интервалы и зазоры разрешены; пустой день и полные сутки тоже.
  const good = [
    [],
    [[0, 1440]],
    [[0, 60], [60, 120], [180, 240]],
    [[0, 1], [1, 1440]],
    [[0, 60], [120, 180], [180, 1440]]
  ];
  for (const day of good) {
    const s = base({ week: [day, [], [], [], [], [], []] });
    assert.equal(Engine.validate(s), s, "валидный день: " + JSON.stringify(day));
  }
  assert.doesNotThrow(function () { Engine.validate(base({ holiday: [[0, 1440]] })); });
});

test("validate: реальные даты, годы покрытия, дубли календаря", function () {
  // 2024 — високосный, 2026 — нет.
  let s = base({
    calendar: { country: "CN", years: [2024], holidays: ["2024-02-29"], workdays: [], useWorkdays: false }
  });
  assert.equal(Engine.validate(s), s);
  s = base({
    calendar: { country: "CN", years: [2026], holidays: ["2026-02-29"], workdays: [], useWorkdays: false }
  });
  rejects(s);
  for (const date of ["2026-02-30", "2026-04-31", "2026-13-01", "2026-00-10", "2026-01-00",
    "2026-1-01", "2026-01-1", "26-01-01", "2026/01/01", "2026-01-01T00:00:00Z", ""]) {
    rejects(base({
      calendar: { country: "NONE", years: [2026], holidays: [date], workdays: [], useWorkdays: false }
    }), "должна отвергаться дата " + JSON.stringify(date));
  }
  rejects(base({
    calendar: { country: "NONE", years: [2026], holidays: [20260101], workdays: [], useWorkdays: false }
  }));

  // Дата не из покрытых лет — ошибка данных, а не тихое принятие.
  rejects(base({
    calendar: { country: "NONE", years: [2026], holidays: ["2025-12-31"], workdays: [], useWorkdays: false }
  }), /годы покрытия|не входит/);
  rejects(base({
    calendar: { country: "NONE", years: [2026], holidays: [], workdays: ["2027-01-04"], useWorkdays: true }
  }), /годы покрытия|не входит/);

  // Дубли внутри каждого списка (дубликаты лет и дат).
  rejects(base({
    calendar: { country: "NONE", years: [2026], holidays: ["2026-01-01", "2026-01-01"], workdays: [], useWorkdays: false }
  }));
  rejects(base({
    calendar: { country: "NONE", years: [2026], holidays: [], workdays: ["2026-01-04", "2026-01-04"], useWorkdays: false }
  }));
  rejects(base({ calendar: { country: "NONE", years: [2026, 2026], holidays: [], workdays: [], useWorkdays: false } }));
  const dupExceptions = base({
    calendar: { country: "NONE", years: [2026], holidays: ["2026-01-01"], workdays: [], useWorkdays: false }
  });
  dupExceptions.exceptions.push({ from: "2026-01-02", to: "2026-01-02", intervals: [] });
  dupExceptions.exceptions.push({ from: "2026-01-02", to: "2026-01-02", intervals: [[0, 60]] });
  rejects(dupExceptions, /пересекаются/);

  // Пропуск в годах не запрещён: это предупреждение при запросе непокрытого года.
  const gap = base({ calendar: { country: "NONE", years: [2024, 2026], holidays: [], workdays: [], useWorkdays: false } });
  assert.equal(Engine.validate(gap), gap);
  assert.equal(Engine.resolve(gap, "2025-01-01").warning,
    "Год 2025 вне покрытия календаря (покрыты: 2024, 2026).");
  assert.equal(Engine.resolve(gap, "2024-02-29").warning, "");

  // Праздник и перенос в один день разрешены: приоритет праздника определён контрактом.
  const both = base({
    calendar: { country: "NONE", years: [2026], holidays: ["2026-01-04"], workdays: ["2026-01-04"], useWorkdays: true },
    holiday: [[100, 200]], workday: [[300, 400]]
  });
  assert.equal(Engine.validate(both), both);
  assert.equal(Engine.resolve(both, "2026-01-04").reason, "Праздник");
  assert.deepEqual(Engine.resolve(both, "2026-01-04").intervals, [[100, 200]]);

  // Дубликаты в разных списках разрешены; дубликат в exceptions — пересечение, отвергается.
  const ex = base();
  ex.exceptions = [{ from: "2026-01-02", to: "2026-01-02", intervals: [] },
    { from: "2026-01-02", to: "2026-01-02", intervals: [[0, 60]] }];
  rejects(ex, /пересекаются/);
});

test("validate: exceptions — from<=to, включительные границы, без пересечений", function () {
  const ex = function (from, to, intervals) {
    return base({ exceptions: [{ from: from, to: to, intervals: intervals || [] }] });
  };
  assert.doesNotThrow(function () { Engine.validate(ex("2026-01-01", "2026-01-01")); });
  assert.doesNotThrow(function () { Engine.validate(ex("2026-01-01", "2026-01-03")); });
  assert.doesNotThrow(function () { Engine.validate(ex("2024-02-29", "2024-02-29")); });

  rejects(ex("2026-01-03", "2026-01-01"), /from|позже/);
  rejects(ex("2026-02-30", "2026-03-01"));
  rejects(ex("2026-01-01", "2026-02-30"));
  rejects(ex("2019-12-31", "2020-01-02"));
  rejects(ex("2099-12-31", "2100-01-01"));

  // Пересечение с учётом включительных границ: Jan 2 — общий день.
  let s = base(); s.exceptions = [
    { from: "2026-01-01", to: "2026-01-02", intervals: [] },
    { from: "2026-01-02", to: "2026-01-03", intervals: [] }
  ];
  rejects(s, /пересекаются/);
  // Вложенный период и одинаковый период тоже пересечения.
  s = base(); s.exceptions = [
    { from: "2026-01-01", to: "2026-01-10", intervals: [] },
    { from: "2026-01-03", to: "2026-01-04", intervals: [[0, 60]] }
  ];
  rejects(s, /пересекаются/);
  s = base(); s.exceptions = [
    { from: "2026-01-05", to: "2026-01-06", intervals: [] },
    { from: "2026-01-05", to: "2026-01-06", intervals: [] }
  ];
  rejects(s, /пересекаются/);

  // Соседние периоды (to + 1 = from) не пересекаются; порядок в массиве не важен.
  s = base(); s.exceptions = [
    { from: "2026-01-05", to: "2026-01-06", intervals: [] },
    { from: "2026-01-01", to: "2026-01-02", intervals: [[1, 2]] },
    { from: "2026-01-03", to: "2026-01-04", intervals: [] }
  ];
  assert.equal(Engine.validate(s), s);
  assert.deepEqual(Engine.resolve(s, "2026-01-02").intervals, [[1, 2]]);

  // Битые интервалы внутри исключения.
  rejects(ex("2026-01-01", "2026-01-01", [[50, 40]]));
  rejects(ex("2026-01-01", "2026-01-01", [[0, 100], [99, 120]]));
});

// ---------------------------------------------------------------------------------------------
// resolve

test("resolve: приоритет исключение > праздник > перенос > неделя", function () {
  const s = layers(true);

  let r = Engine.resolve(s, "2026-01-01"); // праздник, четверг недели
  assert.deepEqual(r.intervals, [[100, 200]]);
  assert.equal(r.reason, "Праздник");
  assert.equal(r.warning, "");

  r = Engine.resolve(s, "2026-01-02"); // начало исключения (пятница)
  assert.deepEqual(r.intervals, [[500, 600]]);
  assert.equal(r.reason, "Исключение");
  r = Engine.resolve(s, "2026-01-03"); // конец исключения включительно, он же workday
  assert.deepEqual(r.intervals, [[500, 600]]);
  assert.equal(r.reason, "Исключение");
  r = Engine.resolve(s, "2026-01-04"); // воскресенье из workdays, useWorkdays=true
  assert.deepEqual(r.intervals, [[300, 400]]);
  assert.equal(r.reason, "Рабочий перенос");
  r = Engine.resolve(s, "2026-01-05"); // исключение с пустыми интервалами глушит неделю
  assert.deepEqual(r.intervals, []);
  assert.equal(r.reason, "Исключение");
  r = Engine.resolve(s, "2026-01-06"); // вторник — недельное расписание
  assert.deepEqual(r.intervals, [[20, 30]]);
  assert.equal(r.reason, "Обычный день");
  r = Engine.resolve(s, "2026-01-07");
  assert.deepEqual(r.intervals, [[30, 40]]);

  // useWorkdays=false: перенос игнорируется, работает неделя (у воскресенья [70,80]).
  const no = layers(false);
  r = Engine.resolve(no, "2026-01-04");
  assert.deepEqual(r.intervals, [[70, 80]]);
  assert.equal(r.reason, "Обычный день");
  r = Engine.resolve(no, "2026-01-03"); // здесь всё ещё исключение — его useWorkdays не касается
  assert.equal(r.reason, "Исключение");

  // Исключение старше праздника.
  const top = layers(true);
  top.exceptions.push({ from: "2026-01-01", to: "2026-01-01", intervals: [[700, 800]] });
  r = Engine.resolve(top, "2026-01-01");
  assert.deepEqual(r.intervals, [[700, 800]]);
  assert.equal(r.reason, "Исключение");

  // Праздник старше переноса.
  const holidayWins = base({
    calendar: { country: "NONE", years: [2026], holidays: ["2026-01-04"], workdays: ["2026-01-04"], useWorkdays: true },
    week: [[], [], [], [], [], [], [[1, 2]]],
    holiday: [[10, 20]], workday: [[30, 40]]
  });
  r = Engine.resolve(holidayWins, "2026-01-04");
  assert.deepEqual(r.intervals, [[10, 20]]);
  assert.equal(r.reason, "Праздник");

  // Пустой недельный день — валидный ответ «не активно».
  r = Engine.resolve(base(), "2026-01-07");
  assert.deepEqual(r.intervals, []);
  assert.equal(r.reason, "Обычный день");
});

test("resolve: предупреждения о покрытии, enabled=false не выключает расчёт, копии результата", function () {
  const s = layers(true);
  assert.equal(Engine.resolve(s, "2026-01-06").warning, "");

  let r = Engine.resolve(s, "2027-01-04");
  assert.equal(r.reason, "Обычный день");
  assert.equal(r.warning, "Год 2027 вне покрытия календаря (покрыты: 2026).");

  r = Engine.resolve(s, "2019-12-30");
  assert.ok(r.warning.includes("2019"));
  assert.ok(r.warning.includes("покрытия календаря"));
  assert.ok(r.warning.includes("поддерживаемого диапазона 2020–2099"));
  r = Engine.resolve(s, "2100-01-04");
  assert.ok(r.warning.includes("2100"));
  assert.ok(r.warning.includes("поддерживаемого диапазона"));

  // enabled=false — только настройка часов, не выключатель расчёта.
  const off = layers(true);
  off.enabled = false;
  off.countdown = false;
  assert.deepEqual(Engine.resolve(off, "2026-01-01"), Engine.resolve(s, "2026-01-01"));
  const ms = Date.UTC(2026, 0, 5, 9, 0); // Пн 12:00 МСК
  assert.deepEqual(Engine.preview(off, ms), Engine.preview(s, ms));
  assert.equal(Engine.preview(off, ms).reason, "Исключение");

  // resolve возвращает копию интервалов: мутация результата не меняет расписание.
  r = Engine.resolve(s, "2026-01-01");
  r.intervals[0][0] = 999;
  assert.deepEqual(Engine.resolve(s, "2026-01-01").intervals, [[100, 200]]);

  // resolve и preview сами вызывают validate.
  assert.throws(function () { Engine.resolve(base({ version: 2 }), "2026-01-01"); });
  assert.throws(function () { Engine.preview(base({ version: 2 }), ms); });

  // Несуществующие календарные даты и не-ISO отвергаются, а не нормализуются.
  for (const bad of ["2026-02-30", "2026-02-29", "2026-13-01", "2026-00-01", "2026-04-31",
    "2026-1-1", "2026-01-01T00:00:00Z", "", null, 20260101]) {
    assert.throws(function () { Engine.resolve(s, bad); }, "должна отвергаться дата " + JSON.stringify(bad));
  }
  // Високосный 2024-02-29 — реальная дата.
  const leap = base({ calendar: { country: "NONE", years: [2024], holidays: [], workdays: [], useWorkdays: false } });
  assert.doesNotThrow(function () { Engine.resolve(leap, "2024-02-29"); });
  assert.equal(Engine.resolve(leap, "2024-02-29").warning, "");
});

// ---------------------------------------------------------------------------------------------
// preview: минуты недели МСК, часовые пояса, шов, until, сегменты

const MSK_MONDAY = Date.UTC(2026, 0, 4, 21, 0); // понедельник 2026-01-05 00:00 МСК

test("NONE с пустыми years: нет предупреждения о непокрытых годах", function () {
  const none = base({ calendar: { country: "NONE", years: [], holidays: [], workdays: [], useWorkdays: false } });
  assert.equal(Engine.validate(none), none);
  for (const date of ["2026-01-05", "2099-12-31"]) {
    const r = Engine.resolve(none, date);
    assert.equal(r.warning, "", date);
    assert.equal(r.reason, "Обычный день", date);
  }
  // За пределами 2020–2099 остаётся только предупреждение о диапазоне, без «непокрытого года».
  assert.equal(Engine.resolve(none, "2019-12-30").warning,
    "Год 2019 вне поддерживаемого диапазона 2020–2099.");
  assert.equal(Engine.resolve(none, "2100-01-04").warning,
    "Год 2100 вне поддерживаемого диапазона 2020–2099.");
  for (const ms of [Date.UTC(2025, 11, 31, 21, 0), MSK_MONDAY, Date.UTC(2027, 11, 31, 9, 0)]) {
    const p = Engine.preview(none, ms);
    assert.equal(p.warning, "", "NONE years=[]: " + new Date(ms).toISOString());
  }
  assert.equal(Engine.preview(none, Date.UTC(2100, 0, 4, 9, 0)).warning,
    "Год 2100 вне поддерживаемого диапазона 2020–2099.");

  // Для явно выбранного календаря с пустыми years предупреждение остаётся.
  const emptyCN = base({ calendar: { country: "CN", years: [], holidays: [], workdays: [], useWorkdays: false } });
  assert.equal(Engine.resolve(emptyCN, "2026-01-05").warning,
    "Год 2026 вне покрытия календаря (покрытых лет нет).");
  assert.equal(Engine.preview(emptyCN, MSK_MONDAY).warning,
    "Год 2026 вне покрытия календаря (покрытых лет нет).");

  // Тихий режим только для NONE с пустыми years; NONE с годами продолжает предупреждать.
  const noneYears = base({ calendar: { country: "NONE", years: [2026], holidays: [], workdays: [], useWorkdays: false } });
  assert.equal(Engine.resolve(noneYears, "2027-01-04").warning,
    "Год 2027 вне покрытия календаря (покрыты: 2026).");
});

test("preview: минуты недели МСК и сдвиги часовых поясов расписания", function () {
  assert.equal(new Date(MSK_MONDAY + 3 * 3600000).toISOString(), "2026-01-05T00:00:00.000Z");

  let p = Engine.preview(oneHour("Europe/Moscow"), MSK_MONDAY);
  assert.deepEqual(p.segments, [[0, 60]]);
  assert.equal(p.minute, 0);
  assert.equal(p.active, true);
  assert.equal(p.until, 60);
  assert.equal(p.reason, "Обычный день");
  assert.equal(p.warning, "");

  // UTC: понедельничный интервал UTC 00:00–01:00 = 03:00–04:00 МСК.
  p = Engine.preview(oneHour("UTC"), MSK_MONDAY);
  assert.deepEqual(p.segments, [[180, 240]]);
  assert.equal(p.minute, 0);
  assert.equal(p.active, false);
  assert.equal(p.until, 180);

  p = Engine.preview(oneHour("UTC"), MSK_MONDAY + 179 * 60000);
  assert.equal(p.minute, 179);
  assert.equal(p.active, false);
  assert.equal(p.until, 1);
  p = Engine.preview(oneHour("UTC"), MSK_MONDAY + 180 * 60000);
  assert.equal(p.minute, 180);
  assert.equal(p.active, true);
  assert.equal(p.until, 60);
  p = Engine.preview(oneHour("UTC"), MSK_MONDAY + 240 * 60000);
  assert.equal(p.minute, 240);
  assert.equal(p.active, false);
  assert.equal(p.until, 10020);

  // Asia/Shanghai: понедельник 00:00–01:00 CST = воскресенье 19:00–20:00 МСК.
  p = Engine.preview(oneHour("Asia/Shanghai"), MSK_MONDAY);
  assert.deepEqual(p.segments, [[9780, 9840]]);
  assert.equal(p.minute, 0);
  assert.equal(p.active, false);
  assert.equal(p.until, 9780);
  p = Engine.preview(oneHour("Asia/Shanghai"), Date.UTC(2026, 0, 4, 16, 0)); // вс 19:00 МСК
  assert.equal(p.minute, 9780);
  assert.equal(p.active, true);
  assert.equal(p.until, 60);
  p = Engine.preview(oneHour("Asia/Shanghai"), Date.UTC(2026, 0, 4, 16, 59)); // вс 19:59 МСК
  assert.equal(p.minute, 9839);
  assert.equal(p.active, true);
  assert.equal(p.until, 1);
  p = Engine.preview(oneHour("Asia/Shanghai"), Date.UTC(2026, 0, 4, 17, 0)); // вс 20:00 МСК
  assert.equal(p.minute, 9840);
  assert.equal(p.active, false);
  assert.equal(p.until, 10020);

  // Полночь МСК — это minute 0, а не какое-либо смещение эпохи.
  assert.equal(Engine.preview(base(), MSK_MONDAY).minute, 0);
  assert.equal(Engine.preview(base(), MSK_MONDAY + 10079 * 60000).minute, 10079);
  assert.equal(Engine.preview(base(), MSK_MONDAY + 10080 * 60000).minute, 0);
});

test("preview: недельный шов — воскресенье+понедельник и UTC-хвост через границу недели", function () {
  const seam = base({ week: [[[0, 60]], [], [], [], [], [], [[1380, 1440]]] }); // вс 23:00–пн 01:00

  let p = Engine.preview(seam, Date.UTC(2026, 0, 11, 20, 30)); // вс 23:30 МСК
  assert.deepEqual(p.segments, [[0, 60], [10020, 10080]]);
  assert.equal(p.minute, 10050);
  assert.equal(p.active, true);
  assert.equal(p.until, 90, "до 01:00 понедельника через шов недели");
  assert.equal(p.reason, "Обычный день");

  p = Engine.preview(seam, Date.UTC(2026, 0, 11, 20, 59)); // вс 23:59 МСК
  assert.equal(p.minute, 10079);
  assert.equal(p.active, true);
  assert.equal(p.until, 61, "в 24:00 активность не прерывается — второй интервал смежен");

  p = Engine.preview(seam, Date.UTC(2026, 0, 11, 21, 0)); // пн 00:00 МСК
  assert.equal(p.minute, 0);
  assert.equal(p.active, true);
  assert.equal(p.until, 60, "активность продолжается после шва недели");
  assert.deepEqual(p.segments, [[0, 60], [10020, 10080]]);

  p = Engine.preview(seam, Date.UTC(2026, 0, 11, 22, 0)); // пн 01:00 МСК
  assert.equal(p.minute, 60);
  assert.equal(p.active, false);
  assert.equal(p.until, 9960, "до воскресенья 23:00 этой недели");

  // UTC-расписание: воскресный UTC-день залезает в понедельник МСК через шов.
  const utcSunday = base({ timeZone: "UTC", week: [[], [], [], [], [], [], [[0, 1440]]] });
  p = Engine.preview(utcSunday, MSK_MONDAY);
  assert.deepEqual(p.segments, [[0, 180], [8820, 10080]]);
  assert.equal(p.minute, 0);
  assert.equal(p.active, true, "вс 21:00 UTC ещё продолжается");
  assert.equal(p.until, 180);
  p = Engine.preview(utcSunday, MSK_MONDAY + 179 * 60000);
  assert.equal(p.active, true);
  assert.equal(p.until, 1);
  p = Engine.preview(utcSunday, MSK_MONDAY + 180 * 60000);
  assert.equal(p.active, false);
  assert.equal(p.until, 8640);
  p = Engine.preview(utcSunday, Date.UTC(2026, 0, 4, 9, 0)); // вс 12:00 МСК = вс 09:00 UTC
  assert.equal(p.minute, 9360);
  assert.equal(p.active, true);
  assert.equal(p.until, 900);

  // Смежные интервалы одного дня в сегментах склеиваются.
  const adj = base({ week: [[[0, 30], [30, 60]], [], [], [], [], [], []] });
  assert.deepEqual(Engine.preview(adj, MSK_MONDAY).segments, [[0, 60]]);
});

test("preview: until, длительные интервалы, полные сутки, null при отсутствии смены", function () {
  const always = base({ week: Array.from({ length: 7 }, function () { return [[0, 1440]]; }) });
  let p = Engine.preview(always, MSK_MONDAY + 720 * 60000);
  assert.deepEqual(p.segments, [[0, 10080]]);
  assert.equal(p.active, true);
  assert.equal(p.until, null, "состояние не изменится никогда");
  assert.equal(p.reason, "Обычный день");

  const never = base();
  p = Engine.preview(never, MSK_MONDAY + 720 * 60000);
  assert.deepEqual(p.segments, []);
  assert.equal(p.active, false);
  assert.equal(p.until, null);

  // Только воскресенье 10:00–11:00: until смотрит за пределы видимой недели.
  const sunday = base({ week: [[], [], [], [], [], [], [[600, 660]]] });
  p = Engine.preview(sunday, MSK_MONDAY);
  assert.deepEqual(p.segments, [[9240, 9300]]);
  assert.equal(p.minute, 0);
  assert.equal(p.active, false);
  assert.equal(p.until, 9240);
  p = Engine.preview(sunday, Date.UTC(2026, 0, 11, 7, 30)); // вс 10:30 МСК
  assert.equal(p.minute, 9270);
  assert.equal(p.active, true);
  assert.equal(p.until, 30);
  p = Engine.preview(sunday, Date.UTC(2026, 0, 11, 8, 0)); // вс 11:00 МСК
  assert.equal(p.minute, 9300);
  assert.equal(p.active, false);
  assert.equal(p.until, 10020);

  // Пн–Пт по 24 часа: один длинный сегмент 0..7200, until через весь блок.
  const workweek = base({ week: [
    [[0, 1440]], [[0, 1440]], [[0, 1440]], [[0, 1440]], [[0, 1440]], [], []
  ] });
  p = Engine.preview(workweek, MSK_MONDAY);
  assert.deepEqual(p.segments, [[0, 7200]]);
  assert.equal(p.active, true);
  assert.equal(p.until, 7200);
  p = Engine.preview(workweek, Date.UTC(2026, 1, 6, 20, 59)); // пт 23:59 МСК
  assert.equal(p.minute, 7199);
  assert.equal(p.active, true);
  assert.equal(p.until, 1);
  p = Engine.preview(workweek, Date.UTC(2026, 1, 6, 21, 0)); // сб 00:00 МСК
  assert.equal(p.minute, 7200);
  assert.equal(p.active, false);
  assert.equal(p.until, 2880);

  // Будущий праздник обрывает активность через несколько суток.
  const hold = base({
    calendar: { country: "NONE", years: [2026], holidays: ["2026-01-10"], workdays: [], useWorkdays: false },
    week: Array.from({ length: 7 }, function () { return [[0, 1440]]; }),
    holiday: []
  });
  p = Engine.preview(hold, MSK_MONDAY);
  assert.deepEqual(p.segments, [[0, 7200], [8640, 10080]]);
  assert.equal(p.active, true);
  assert.equal(p.until, 7200, "праздник 10 января наступит через 5 суток");
  p = Engine.preview(hold, Date.UTC(2026, 0, 9, 21, 0)); // сб 10 января 00:00 МСК
  assert.equal(p.minute, 7200);
  assert.equal(p.active, false);
  assert.equal(p.until, 1440);
  assert.equal(p.reason, "Праздник");
});

test("preview: причина, праздники, исключения, предупреждения", function () {
  const s = layers(true);
  let p = Engine.preview(s, Date.UTC(2026, 0, 5, 9, 0)); // пн 5 янв 12:00 МСК, исключение []
  assert.equal(p.minute, 720);
  assert.equal(p.active, false);
  assert.equal(p.until, 740, "до вторника 00:20");
  assert.equal(p.reason, "Исключение");
  assert.equal(p.warning, "");

  p = Engine.preview(s, Date.UTC(2026, 0, 5, 21, 0)); // вт 6 янв 00:00 МСК
  assert.equal(p.minute, 1440);
  assert.equal(p.active, false);
  assert.equal(p.until, 20);
  assert.equal(p.reason, "Обычный день");

  p = Engine.preview(s, Date.UTC(2025, 11, 31, 23, 0)); // чт 1 янв 02:00 МСК, праздник 02:00–03:20
  assert.equal(p.minute, 4440);
  assert.equal(p.reason, "Праздник");
  assert.equal(p.active, true);
  assert.equal(p.until, 80);

  p = Engine.preview(s, Date.UTC(2026, 0, 3, 9, 0)); // сб 3 янв 12:00 МСК, исключение
  assert.equal(p.reason, "Исключение");
  assert.equal(p.active, false);

  // Начало недели может цеплять непокрытый 2025 год: предупреждаем о всей неделе.
  assert.equal(p.warning, "Год 2025 вне покрытия календаря (покрыты: 2026).");

  const d = Engine.demo();
  p = Engine.preview(d, Date.UTC(2026, 0, 10, 9, 0)); // сб 10 янв 12:00 МСК
  assert.equal(p.reason, "Обычный день");
  assert.equal(p.active, true);
  assert.equal(p.warning, "");
  p = Engine.preview(d, Date.UTC(2026, 1, 17, 9, 0)); // вт 17 фев 12:00 МСК — Китайский Новый год
  assert.equal(p.reason, "Праздник");
  assert.equal(p.active, true);
  assert.deepEqual(p.segments, [[0, 10080]]);
  assert.equal(p.until, 9600);
  assert.equal(p.warning, "");

  // Demo теперь покрывает и 2026, и 2027: конец 2026 и весь 2027 без предупреждений.
  p = Engine.preview(d, Date.UTC(2026, 11, 31, 9, 0)); // 31 дек 12:00 МСК
  assert.equal(p.warning, "");
  assert.ok(p.segments.length > 0);
  p = Engine.preview(d, Date.UTC(2027, 0, 4, 9, 0)); // 2027 год покрыт
  assert.equal(p.warning, "");
  p = Engine.preview(d, Date.UTC(2027, 11, 30, 9, 0)); // неделя МСК задевает 2028
  assert.equal(p.warning, "Год 2028 вне покрытия календаря (покрыты: 2026, 2027).");
  p = Engine.preview(d, MSK_MONDAY); // понедельник 5 янв 2026 00:00 МСК
  assert.equal(p.minute, 0);
  assert.equal(p.warning, "");
});

test("preview: аргумент ms и форма результата", function () {
  const d = Engine.demo();
  for (const bad of [undefined, null, NaN, Infinity, -Infinity, "0", 0.5, 1e30]) {
    assert.throws(function () { Engine.preview(d, bad); }, "ms должен быть целым safe integer: " + String(bad));
  }
  const p = Engine.preview(d, MSK_MONDAY);
  assert.deepEqual(Object.keys(p).sort(), ["active", "minute", "reason", "segments", "until", "warning"]);
  assert.equal(typeof p.active, "boolean");
  assert.ok(Number.isInteger(p.minute) && p.minute >= 0 && p.minute < 10080);
  assert.ok(p.until === null || (Number.isInteger(p.until) && p.until >= 1));
  assert.equal(typeof p.reason, "string");
  assert.equal(typeof p.warning, "string");
  assert.ok(Array.isArray(p.segments));
  let prev = -1;
  for (const seg of p.segments) {
    assert.ok(Array.isArray(seg) && seg.length === 2);
    assert.ok(Number.isInteger(seg[0]) && Number.isInteger(seg[1]));
    assert.ok(seg[0] < seg[1] && seg[1] <= 10080 && seg[0] >= 0);
    assert.ok(seg[0] > prev, "сегменты отсортированы и не пересекаются");
    prev = seg[1];
  }
  assert.equal(p.active, p.segments.some(function (seg) { return seg[0] <= p.minute && p.minute < seg[1]; }));
});

test("preview: инварианты active/segments/until на выборке по 2026–2027 годам", function () {
  const d = Engine.demo();
  const start = Date.UTC(2026, 0, 1);
  const end = Date.UTC(2028, 0, 1);
  const reasons = ["Исключение", "Праздник", "Рабочий перенос", "Обычный день"];
  let checked = 0;
  for (let ms = start; ms < end; ms += 13 * 3600 * 1000) {
    const p = Engine.preview(d, ms);
    checked++;
    assert.equal(p.active, p.segments.some(function (seg) {
      return seg[0] <= p.minute && p.minute < seg[1];
    }), "active должен совпадать с сегментами");
    assert.ok(reasons.includes(p.reason));
    for (let i = 0; i < p.segments.length; i++) {
      assert.ok(p.segments[i][0] < p.segments[i][1]);
      if (i > 0) assert.ok(p.segments[i - 1][1] < p.segments[i][0], "соседние сегменты склеены");
    }
    if (p.until !== null) {
      assert.ok(Number.isInteger(p.until) && p.until >= 1);
      const after = Engine.preview(d, ms + p.until * 60000);
      assert.notEqual(after.active, p.active, "через until состояние должно переключиться");
      if (p.until > 1) {
        const before = Engine.preview(d, ms + (p.until - 1) * 60000);
        assert.equal(before.active, p.active, "до until состояние ещё не меняется");
      }
    }
  }
  assert.ok(checked > 1000);
});

test("системная TZ не участвует: подмена process.env.TZ", function () {
  const d = Engine.demo();
  const ms = Date.UTC(2026, 0, 4, 21, 0);
  const expectedPreview = JSON.stringify(Engine.preview(d, ms));
  const expectedResolve = JSON.stringify(Engine.resolve(d, "2026-02-17"));
  const oldTZ = process.env.TZ;
  try {
    for (const zone of ["Pacific/Kiritimati", "America/Los_Angeles", "Europe/Moscow"]) {
      process.env.TZ = zone;
      const windowEngine = loadWindowEngine(); // свежий контекст после подмены TZ
      assert.equal(JSON.stringify(windowEngine.preview(windowEngine.demo(), ms)), expectedPreview, zone);
      assert.equal(JSON.stringify(windowEngine.resolve(windowEngine.demo(), "2026-02-17")), expectedResolve, zone);
      assert.equal(JSON.stringify(Engine.preview(d, ms)), expectedPreview, zone);
    }
  } finally {
    if (oldTZ === undefined) delete process.env.TZ;
    else process.env.TZ = oldTZ;
  }
});

// ---------------------------------------------------------------------------------------------
// JSON Schema 2020-12: минимальный валидатор подмножества, которого достаточно для этой схемы

function resolvePointer(root, ref) {
  if (!ref.startsWith("#/")) throw new Error("Неподдерживаемый $ref: " + ref);
  return ref.slice(2).split("/").map(function (part) {
    return part.replace(/~1/g, "/").replace(/~0/g, "~");
  }).reduce(function (obj, key) { return obj[key]; }, root);
}

function jsonType(value) {
  if (value === null) return "null";
  if (Array.isArray(value)) return "array";
  if (typeof value === "number") return Number.isInteger(value) ? "integer" : "number";
  return typeof value;
}

function typeMatches(expected, value) {
  const actual = jsonType(value);
  if (expected === "number") return actual === "number" || actual === "integer";
  return actual === expected;
}

function schemaErrors(root, node, value, at, out) {
  at = at || "$";
  out = out || [];
  if (node === false) { out.push(at + ": запрещено схемой"); return out; }
  if (node === true || node === undefined) return out;
  if (node.$ref) {
    schemaErrors(root, resolvePointer(root, node.$ref), value, at, out);
  }
  if (node.type && !typeMatches(node.type, value)) {
    out.push(at + ": ожидается тип " + node.type + ", получен " + jsonType(value));
    return out;
  }
  if (Object.prototype.hasOwnProperty.call(node, "const") && JSON.stringify(value) !== JSON.stringify(node.const)) {
    out.push(at + ": не равно const " + JSON.stringify(node.const));
  }
  if (node.enum && !node.enum.some(function (e) { return JSON.stringify(e) === JSON.stringify(value); })) {
    out.push(at + ": не входит в enum");
  }
  if (typeof value === "string") {
    if (node.minLength !== undefined && value.length < node.minLength) out.push(at + ": короче minLength");
    if (node.pattern && !new RegExp(node.pattern).test(value)) out.push(at + ": не подходит под pattern");
  }
  if (typeof value === "number") {
    if (node.minimum !== undefined && value < node.minimum) out.push(at + ": меньше minimum");
    if (node.maximum !== undefined && value > node.maximum) out.push(at + ": больше maximum");
  }
  if (Array.isArray(value)) {
    if (node.minItems !== undefined && value.length < node.minItems) out.push(at + ": меньше minItems");
    if (node.maxItems !== undefined && value.length > node.maxItems) out.push(at + ": больше maxItems");
    if (node.uniqueItems && new Set(value.map(function (x) { return JSON.stringify(x); })).size !== value.length) {
      out.push(at + ": есть повторы uniqueItems");
    }
    const prefix = node.prefixItems || [];
    for (let i = 0; i < value.length; i++) {
      if (i < prefix.length) schemaErrors(root, prefix[i], value[i], at + "[" + i + "]", out);
      else if (node.items === false) out.push(at + "[" + i + "]: лишний элемент");
      else if (node.items && typeof node.items === "object") schemaErrors(root, node.items, value[i], at + "[" + i + "]", out);
    }
  }
  if (value !== null && typeof value === "object" && !Array.isArray(value)) {
    const properties = node.properties || {};
    for (const key of node.required || []) {
      if (!Object.prototype.hasOwnProperty.call(value, key)) out.push(at + ": нет поля " + key);
    }
    for (const key of Object.keys(value)) {
      if (Object.prototype.hasOwnProperty.call(properties, key)) {
        schemaErrors(root, properties[key], value[key], at + "." + key, out);
      } else if (node.additionalProperties === false) {
        out.push(at + "." + key + ": лишнее поле");
      } else if (node.additionalProperties && typeof node.additionalProperties === "object") {
        schemaErrors(root, node.additionalProperties, value[key], at + "." + key, out);
      }
    }
  }
  return out;
}

function schemaValidate(value) {
  return schemaErrors(SCHEMA, SCHEMA, value, "$", []);
}

test("schema.json: JSON Schema 2020-12, согласована с demo и ловит лишние поля", function () {
  assert.equal(SCHEMA.$schema, "https://json-schema.org/draft/2020-12/schema");
  assert.equal(SCHEMA.additionalProperties, false);
  assert.equal(SCHEMA.properties.week.minItems, 7);
  assert.equal(SCHEMA.properties.week.maxItems, 7);
  assert.deepEqual(schemaValidate(Engine.demo()), []);
  assert.deepEqual(schemaValidate(layers(true)), []);
  assert.deepEqual(schemaValidate(oneHour("UTC")), []);

  let bad = Engine.demo(); bad.extra = 1;
  assert.ok(schemaValidate(bad).some(function (e) { return e.includes("лишнее поле"); }));
  bad = Engine.demo(); bad.calendar.extra = 1;
  assert.ok(schemaValidate(bad).length > 0);
  bad = Engine.demo(); bad.exceptions = [{ from: "2026-01-01", to: "2026-01-01", intervals: [], x: 1 }];
  assert.ok(schemaValidate(bad).length > 0);
  bad = Engine.demo(); delete bad.calendar.holidays;
  assert.ok(schemaValidate(bad).length > 0);
  bad = Engine.demo(); bad.week[0] = [[0, 1441]];
  assert.ok(schemaValidate(bad).length > 0, "1441 вне maximum 1440");
  bad = Engine.demo(); bad.exceptions = [{ from: "2026-01-05", to: "2026-01-01", intervals: [] }];
  assert.deepEqual(schemaValidate(bad), [], "JSON Schema не выражает from<=to — это ловит Engine.validate");

  // Объектные $defs тоже закрыты от лишних полей.
  for (const name of ["calendar", "exception"]) {
    assert.equal(SCHEMA.$defs[name].additionalProperties, false, name);
  }
  assert.ok(SCHEMA.$defs.date.pattern);
  assert.ok(SCHEMA.$defs.interval.prefixItems.length === 2);
});
