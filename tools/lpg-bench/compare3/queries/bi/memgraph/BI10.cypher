// BI10 for Memgraph, changed from neo4j/queries/bi-10.cypher: *BFS replaces
// apoc.path.subgraphNodes (persons at a distance from $minPathDistance to
// $maxPathDistance). Without parentheses Memgraph takes the bound for a map of
// properties.
MATCH (startPerson:Person {id: $personId})
MATCH path = (startPerson)-[:KNOWS *BFS ..($maxPathDistance)]-(expertCandidatePerson:Person)
WITH expertCandidatePerson, size(relationships(path)) AS distance
WHERE distance >= $minPathDistance
MATCH
  (expertCandidatePerson)-[:IS_LOCATED_IN]->(:City)-[:IS_PART_OF]->(:Country {name: $country}),
  (expertCandidatePerson)<-[:HAS_CREATOR]-(message:Message)-[:HAS_TAG]->(:Tag)-[:HAS_TYPE]->
  (:TagClass {name: $tagClass})
MATCH (message)-[:HAS_TAG]->(tag:Tag)
RETURN
  expertCandidatePerson.id,
  tag.name,
  count(DISTINCT message) AS messageCount
ORDER BY messageCount DESC, tag.name ASC, expertCandidatePerson.id ASC
LIMIT 100
