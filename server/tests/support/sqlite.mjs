let context;
let opened = false;
function bindStorage(ctx) {
  context = ctx;
  opened = false;
}
const states = new WeakMap();
const internal = "name NOT LIKE 'sqlite_%' AND name NOT LIKE '_cf_%'";
function dropAll(storage) {
  let lastError;
  for (let pass = 0; pass < 6; pass++) {
    const objects = storage.sql.exec(`SELECT type, name FROM sqlite_master WHERE type IN ('view', 'table') AND ${internal} ORDER BY type DESC`).toArray();
    if (objects.length === 0) return;
    for (const { type, name } of objects) {
      try {
        storage.sql.exec(`DROP ${type.toUpperCase()} IF EXISTS "${name.replaceAll('"', '""')}"`).toArray();
      } catch (e) {
        lastError = e;
      }
    }
  }
  const left = storage.sql.exec(`SELECT name FROM sqlite_master WHERE type IN ('view', 'table') AND ${internal}`).toArray();
  if (left.length > 0) throw new Error(`could not drop ${left.map((row) => row.name).join(", ")}: ${lastError}`);
}
function stateOf(storage) {
  let state = states.get(storage);
  if (!state) {
    dropAll(storage);
    states.set(storage, state = { baseline: null, dirty: false, leftover: false, pragmas: new Map() });
  }
  return state;
}
function signature(storage) {
  return JSON.stringify(storage.sql.exec(`SELECT type, name, tbl_name, sql FROM sqlite_master WHERE ${internal} ORDER BY type, name`).toArray());
}
function dataTables(storage) {
  const tables = storage.sql.exec(`SELECT name, sql FROM sqlite_master WHERE type='table' AND ${internal}`).toArray();
  const virtual = tables.filter((t) => /^CREATE VIRTUAL TABLE/i.test(t.sql)).map((t) => t.name);
  const plain = tables.filter((t) => !virtual.includes(t.name) && !virtual.some((v) => t.name.startsWith(`${v}_`))).map((t) => t.name);
  return { virtual, plain };
}
function seedRows(storage) {
  const seed = [];
  for (const name of dataTables(storage).plain) {
    const rows = storage.sql.exec(`SELECT * FROM "${name}"`).toArray();
    if (rows.length > 0) seed.push({ name, rows });
  }
  return seed;
}
function clearRows(storage, state) {
  if (signature(storage) !== state.baseline.signature) return false;
  const { virtual, plain } = dataTables(storage);
  storage.transactionSync(() => {
    storage.sql.exec("PRAGMA defer_foreign_keys = ON");
    for (let pass = 0; ; pass++) {
      for (const name of plain) storage.sql.exec(`DELETE FROM "${name}"`);
      for (const name of virtual) storage.sql.exec(`INSERT INTO "${name}"("${name}") VALUES('delete-all')`);
      if (plain.every((name) => storage.sql.exec(`SELECT 1 FROM "${name}" LIMIT 1`).toArray().length === 0)) break;
      if (pass >= 2) throw new Error("baseline rows could not be cleared");
    }
    for (const { name, rows } of state.baseline.seed) {
      for (const row of rows) {
        const columns = Object.keys(row);
        storage.sql.exec(`INSERT INTO "${name}"(${columns.map((c) => `"${c}"`).join(",")}) VALUES (${columns.map(() => "?").join(",")})`, ...columns.map((c) => row[c])).toArray();
      }
    }
  });
  return true;
}
function restorePragmas(storage, state) {
  for (const [name, value] of state.pragmas) storage.sql.exec(`PRAGMA ${name} = ${value}`).toArray();
  state.pragmas.clear();
}
function release(storage, state) {
  let cleared = false;
  try {
    cleared = clearRows(storage, state);
  } catch {
    cleared = false;
  }
  if (!cleared) {
    dropAll(storage);
    state.baseline = null;
  }
  restorePragmas(storage, state);
  state.dirty = false;
}
class DatabaseSync {
  #storage;
  get storage() {
    if (this.state.owner !== this) throw Error("This database fixture was closed or replaced by a later test");
    return this.#storage;
  }
  constructor() {
    if (!context) throw Error("SQLite requires a test Durable Object");
    if (opened) throw Error("Concurrent database fixtures require distinct Durable Objects");
    opened = true;
    this.#storage = context.storage;
    this.state = stateOf(this.#storage);
    this.state.owner = this;
    if (this.state.dirty) release(this.storage, this.state);
    if (this.state.leftover) {
      dropAll(this.storage);
      restorePragmas(this.storage, this.state);
      this.state.leftover = false;
    }
    this.parked = this.state.baseline !== null;
    this.mode = "empty";
    this.touched = false;
  }
  unpark() {
    if (this.parked) {
      dropAll(this.storage);
      this.state.baseline = null;
      this.parked = false;
    }
  }
  touch() {
    if (this.state.owner !== this) throw Error("This database fixture was closed or replaced by a later test");
    this.unpark();
    this.touched = true;
    if (this.mode === "empty") this.state.leftover = true;
  }
  untouched() {
    return this.mode === "empty" && !this.touched;
  }
  claimBaseline(oauth) {
    if (!this.untouched() || !this.parked || this.state.baseline.oauth !== oauth) return false;
    this.parked = false;
    this.mode = "baseline";
    this.state.dirty = true;
    return true;
  }
  recordBaseline(oauth) {
    this.state.baseline = { oauth, signature: signature(this.storage), seed: seedRows(this.storage) };
    this.state.dirty = true;
    this.state.leftover = false;
    this.mode = "baseline";
  }
  exec(sql) {
    if (/^PRAGMA foreign_keys\s*=/i.test(sql)) return;
    this.touch();
    const pragma = /^\s*PRAGMA\s+(\w+)\s*=/i.exec(sql)?.[1];
    if (pragma && !this.state.pragmas.has(pragma)) {
      this.state.pragmas.set(pragma, Object.values(this.storage.sql.exec(`PRAGMA ${pragma}`).toArray()[0] ?? { value: 0 })[0]);
    }
    return this.storage.sql.exec(sql).toArray();
  }
  prepare(sql) {
    this.touch();
    const exec = (values) => this.storage.sql.exec(sql, ...values);
    return { get: (...v) => exec(v).toArray()[0], all: (...v) => exec(v).toArray(), run: (...v) => {
      exec(v).toArray();
      return { changes: this.storage.sql.exec("SELECT changes() AS n").one().n };
    } };
  }
  transaction(fn) {
    this.touch();
    return this.storage.transactionSync(fn);
  }
  close() {
    if (this.state.owner !== this) return;
    if (this.mode === "baseline") release(this.storage, this.state);
    else if (this.touched) {
      dropAll(this.storage);
      restorePragmas(this.storage, this.state);
      this.state.leftover = false;
    }
    this.state.owner = null;
    opened = false;
  }
}
export {
  DatabaseSync,
  bindStorage
};
