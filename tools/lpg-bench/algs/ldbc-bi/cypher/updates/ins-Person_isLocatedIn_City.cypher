// Source: https://github.com/ldbc/ldbc_snb_bi @ 47dd38b, neo4j/dml/ins-Person_isLocatedIn_City.cypher.
// Copyright [2020-]2026 Linked Data Benchmark Council, Apache License 2.0 (LICENSE.txt).
// Changes: none.
LOAD CSV FROM 'file:///inserts/dynamic/Person_isLocatedIn_City/' + $batch + '/' + $csv_file AS row FIELDTERMINATOR '|'
WITH
  datetime(row[0]) AS creationDate,
  toInteger(row[1]) AS personId,
  toInteger(row[2]) AS cityId
MATCH (person:Person {id: personId}), (city:City {id: cityId})
CREATE (person)-[:IS_LOCATED_IN {creationDate: creationDate}]->(city)
RETURN count(*)
