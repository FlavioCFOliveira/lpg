// Source: https://github.com/ldbc/ldbc_snb_bi @ 47dd38b, neo4j/dml/ins-Forum_hasModerator_Person.cypher.
// Copyright [2020-]2026 Linked Data Benchmark Council, Apache License 2.0 (LICENSE.txt).
// Changes: none.
LOAD CSV FROM 'file:///inserts/dynamic/Forum_hasModerator_Person/' + $batch + '/' + $csv_file AS row FIELDTERMINATOR '|'
WITH
  datetime(row[0]) AS creationDate,
  toInteger(row[1]) AS forumId,
  toInteger(row[2]) AS personId
MATCH (forum:Forum {id: forumId}), (person:Person {id: personId})
CREATE (forum)-[:HAS_MODERATOR {creationDate: creationDate}]->(person)
RETURN count(*)
