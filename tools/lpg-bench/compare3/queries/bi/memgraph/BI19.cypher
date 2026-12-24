// BI19 for Memgraph, changed from neo4j/queries/bi-19.cypher: *WSHORTEST over
// the edges of precompute/BI19-create.cypher replaces
// gds.shortestPath.dijkstra.stream.
/*
:params { city1Id: 669, city2Id: 648 }
*/
MATCH
  (person1:Person)-[:IS_LOCATED_IN]->(city1:City {id: $city1Id}),
  (person2:Person)-[:IS_LOCATED_IN]->(city2:City {id: $city2Id})
MATCH (person1)-[:BI19_PATH *WSHORTEST (r, n | r.weight) totalCost]->(person2)
WITH person1.id AS person1Id, person2.id AS person2Id, totalCost AS totalWeight
ORDER BY totalWeight ASC, person1Id ASC, person2Id ASC
WITH collect({person1Id: person1Id, person2Id: person2Id, totalWeight: totalWeight}) AS results
UNWIND results AS result
WITH results, result.person1Id AS person1Id, result.person2Id AS person2Id, result.totalWeight AS totalWeight
WHERE totalWeight = results[0].totalWeight
RETURN person1Id, person2Id, totalWeight
ORDER BY person1Id, person2Id
