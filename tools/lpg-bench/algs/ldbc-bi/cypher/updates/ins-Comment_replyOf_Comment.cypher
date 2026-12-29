// Source: https://github.com/ldbc/ldbc_snb_bi @ 47dd38b, neo4j/dml/ins-Comment_replyOf_Comment.cypher.
// Copyright [2020-]2026 Linked Data Benchmark Council, Apache License 2.0 (LICENSE.txt).
// Changes: none.
LOAD CSV FROM 'file:///inserts/dynamic/Comment_replyOf_Comment/' + $batch + '/' + $csv_file AS row FIELDTERMINATOR '|'
WITH
  datetime(row[0]) AS creationDate,
  toInteger(row[1]) AS commentId,
  toInteger(row[2]) AS parentCommentId
MATCH (comment:Comment {id: commentId}), (parentComment:Comment {id: parentCommentId})
CREATE (comment)-[:REPLY_OF {creationDate: creationDate}]->(parentComment)
RETURN count(*)
