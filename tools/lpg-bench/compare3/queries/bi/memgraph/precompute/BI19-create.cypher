// BI19 for Memgraph, changed from neo4j/queries/bi-19-create-graph.cypher:
// edges BI19_PATH with the weight replace the projection of Neo4j's Graph
// Data Science library.
MATCH
  (personA:Person)-[:KNOWS]-(personB:Person),
  (personA)<-[:HAS_CREATOR]-(:Message)-[replyOf:REPLY_OF]-(:Message)-[:HAS_CREATOR]->(personB)
WITH personA, personB, count(replyOf) AS numInteractions
CREATE (personA)-[:BI19_PATH {weight: CASE WHEN round(40-sqrt(numInteractions)) > 1 THEN round(40-sqrt(numInteractions)) ELSE 1 END}]->(personB)
