//! External object references (GH01, IE001; rmp #588): what
//! `CREATE GRAPH TYPE t AS COPY OF '<uri>'` copies.
//!
//! The standard leaves to the implementation what a URI identifies. Here the
//! application decides: lpg opens no file and no connection for it. The
//! statement asks the [`GraphTypeResolver`] of [`crate::Options`] once it is
//! authorised and before it takes a lock.

use crate::auth::BoxFuture;
use crate::error::Error;

/// Gives the graph types that external object references name.
pub trait GraphTypeResolver: Send + Sync {
    /// The text of the graph type that `uri` identifies for `principal`, the
    /// session's, or `None` if it identifies none, which fails the statement
    /// with 42002.
    ///
    /// The text is a graph type specification in braces, such as
    /// `{(:Person {name STRING}), (:Person)-[:KNOWS]->(:Person)}`, and
    /// nothing else. lpg reads it with the limits of a statement, never runs
    /// it, and refuses it with the code that the same text would have in a
    /// statement.
    ///
    /// `uri` is the text that the statement has: check it before you open
    /// what it names, since the principal chose it. The statement waits for
    /// the answer, up to its time limit; the future is dropped when the
    /// statement is stopped. In an explicit transaction, the locks of its
    /// earlier statements are held meanwhile. An `EXPLAIN` does not ask.
    ///
    /// # Errors
    ///
    /// Any error fails the statement as it is.
    fn graph_type<'a>(
        &'a self,
        principal: &'a str,
        uri: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Error>>;
}
