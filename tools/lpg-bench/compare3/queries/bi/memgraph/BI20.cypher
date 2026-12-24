// BI20 for Memgraph, changed from neo4j/queries/bi-20.cypher: *WSHORTEST over
// the edges of precompute/BI20-create.cypher replaces
// gds.shortestPath.dijkstra.stream.
/*
:params { company: 'Falcon_Air', person2Id: 66 }
*/
MATCH
  (company:Company {name: $company})<-[:WORK_AT]-(person1:Person),
  (person2:Person {id: $person2Id})
WHERE person1.id <> $person2Id
MATCH (person1)-[:BI20_PATH *WSHORTEST (r, n | r.weight) totalCost]->(person2)
WITH person1.id AS person1Id, totalCost AS totalWeight
ORDER BY totalWeight ASC
WITH collect({person1Id: person1Id, totalWeight: totalWeight}) AS results
UNWIND results AS result
WITH results, result.person1Id AS person1Id, result.totalWeight AS totalWeight
WHERE totalWeight = results[0].totalWeight
RETURN person1Id, totalWeight
ORDER BY person1Id ASC
LIMIT 20
