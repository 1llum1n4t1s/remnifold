// Rust host discovers every migration before bundling the test Worker.
import { migrations, applyMigrations as applyAll } from 'remnifold:migrations';
export { migrations };
// 移行は DDL が約 100 ms かかる。空の DB への全移行の後は、そのスキーマを DatabaseSync が基準として覚え、
// 次のテストは移行を当てずに基準（行は移行直後の状態）を使う（support/sqlite.mjs）。部分的な移行は従来どおり db.exec で当てる。
export function applyMigrations(db, oauth = true) {
  if (db.claimBaseline?.(oauth)) return;
  const fresh = db.untouched?.() === true;
  applyAll(db, oauth);
  if (fresh) db.recordBaseline(oauth);
}
