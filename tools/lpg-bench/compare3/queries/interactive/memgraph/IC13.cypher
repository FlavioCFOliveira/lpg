// IC13 for Memgraph, changed from ../cypher/IC13.cypher: shortestPath() does
// not exist, *BFS does the same.
MATCH (person1:Person {id: $person1Id}), (person2:Person {id: $person2Id})
MATCH path = (person1)-[:KNOWS *BFS]-(person2)
RETURN size(relationships(path)) AS shortestPathLength
