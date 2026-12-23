//! Panika w środku instrukcji (nasz błąd) nie może zostawić transakcji, którą da się zatwierdzić ze zmianami zrobionymi do połowy.
//! Warstwa JDBC łapie panikę i dalej używa tego samego połączenia.

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::{Db, Error, Value};

fn count(db: &Db) -> Value {
    db.query("SELECT count(*) FROM t", &[]).unwrap().next().unwrap().unwrap()[0].clone()
}

#[test]
fn panic_inside_a_statement_aborts_the_transaction() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[]).unwrap();
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    let result = catch_unwind(AssertUnwindSafe(|| tx.sql(|_, _, _| -> crate::Result<()> { panic!("test") })));
    assert!(result.is_err());
    assert!(matches!(tx.execute("INSERT INTO t VALUES (2)", &[]), Err(Error::TransactionAborted)));
    assert!(matches!(tx.commit(), Err(Error::TransactionAborted)));
    assert_eq!(count(&db), Value::BigInt(0));

    // tak samo przy kluczach i wartościach
    let mut tx = db.begin().unwrap();
    tx.put(b"a", b"1").unwrap();
    let result = catch_unwind(AssertUnwindSafe(|| tx.run(|_| -> crate::Result<()> { panic!("test") })));
    assert!(result.is_err());
    assert!(matches!(tx.commit(), Err(Error::TransactionAborted)));
    assert_eq!(db.get(b"a").unwrap(), None);
}

#[test]
fn savepoint_recovers_from_a_panic() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[]).unwrap();
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    tx.savepoint("s").unwrap();
    let result = catch_unwind(AssertUnwindSafe(|| {
        tx.sql(|view, _, _| -> crate::Result<()> {
            view.savepoint()?; // dowolna praca na widoku przed paniką
            panic!("test")
        })
    }));
    assert!(result.is_err());
    assert!(matches!(tx.execute("INSERT INTO t VALUES (2)", &[]), Err(Error::TransactionAborted)));
    tx.rollback_to("s").unwrap();
    tx.execute("INSERT INTO t VALUES (3)", &[]).unwrap();
    tx.commit().unwrap();
    assert_eq!(count(&db), Value::BigInt(2));
    db.check_integrity().unwrap();
}
