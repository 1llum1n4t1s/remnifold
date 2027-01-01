import { migrations, applyMigrations as applyAll } from 'remnifold:migrations';
export { migrations };
export function applyMigrations(db, oauth = true) {
  if (db.claimBaseline?.(oauth)) return;
  const fresh = db.untouched?.() === true;
  applyAll(db, oauth);
  if (fresh) db.recordBaseline(oauth);
}
