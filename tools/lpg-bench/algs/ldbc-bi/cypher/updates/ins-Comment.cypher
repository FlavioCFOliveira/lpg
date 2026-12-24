// Source: https://github.com/ldbc/ldbc_snb_bi @ 47dd38b, neo4j/dml/ins-Comment.cypher.
// Copyright [2020-]2026 Linked Data Benchmark Council, Apache License 2.0 (LICENSE.txt).
// Changes: an empty text becomes null, as the import of the initial snapshot makes it
// (--ignore-empty-strings=true): LOAD CSV reads a quoted empty field as an empty string.
LOAD CSV FROM 'file:///inserts/dynamic/Comment/' + $batch + '/' + $csv_file AS row FIELDTERMINATOR '|'
WITH
  datetime(row[0]) AS creationDate,
  toInteger(row[1]) AS id,
  row[2] AS locationIP,
  row[3] AS browserUsed,
  nullIf(row[4], '') AS content,
  toInteger(row[5]) AS length
CREATE (c:Comment:Message {
    creationDate: creationDate,
    id: id,
    locationIP: locationIP,
    browserUsed: browserUsed,
    content: content,
    length: length
  })
RETURN count(*)
