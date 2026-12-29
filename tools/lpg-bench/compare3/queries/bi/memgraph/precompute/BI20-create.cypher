// BI20 for Memgraph, changed from neo4j/queries/bi-20-create-graph.cypher:
// edges BI20_PATH with the weight replace the projection of Neo4j's Graph
// Data Science library.
MATCH
  (personA:Person)-[:KNOWS]-(personB:Person),
  (personA)-[saA:STUDY_AT]->(u:University)<-[saB:STUDY_AT]-(personB)
WITH personA, personB, min(abs(saA.classYear - saB.classYear)) + 1 AS weight
CREATE (personA)-[:BI20_PATH {weight: weight}]->(personB)
