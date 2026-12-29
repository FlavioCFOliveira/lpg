// Source: https://github.com/ldbc/ldbc_snb_bi @ 47dd38b, neo4j/dml/ins-Post.cypher.
// Copyright [2020-]2026 Linked Data Benchmark Council, Apache License 2.0 (LICENSE.txt).
// Changes: an empty text becomes null, as the import of the initial snapshot makes it
// (--ignore-empty-strings=true): LOAD CSV reads a quoted empty field as an empty string.
LOAD CSV FROM 'file:///inserts/dynamic/Post/' + $batch + '/' + $csv_file AS row FIELDTERMINATOR '|'
WITH
  datetime(row[0]) AS creationDate,
  toInteger(row[1]) AS id,
  nullIf(row[2], '') AS imageFile,
  row[3] AS locationIP,
  row[4] AS browserUsed,
  nullIf(row[5], '') AS language,
  nullIf(row[6], '') AS content,
  toInteger(row[7]) AS length
CREATE (post:Post:Message {
    creationDate: creationDate,
    id: id,
    imageFile: imageFile,
    locationIP: locationIP,
    browserUsed: browserUsed,
    language: language,
    content: content,
    length: length
  })
RETURN count(*)
