// IC14 for Memgraph, changed from ../cypher/IC14.cypher: allShortestPaths()
// does not exist, *ALLSHORTEST with the weight 1 does the same; the pattern
// comprehensions per edge are OPTIONAL MATCH clauses, one per direction and
// kind of reply (1.0 for a reply to a post, 0.5 for one to a comment).
MATCH (person1:Person {id: $person1Id}), (person2:Person {id: $person2Id})
MATCH path = (person1)-[:KNOWS *ALLSHORTEST (r, n | 1)]-(person2)
WITH [x IN nodes(path) | x.id] AS personIdsInPath, relationships(path) AS edges
UNWIND edges AS e
WITH personIdsInPath, startNode(e) AS a, endNode(e) AS b
OPTIONAL MATCH (a)<-[:HAS_CREATOR]-(c1:Comment)-[:REPLY_OF]->(:Post)-[:HAS_CREATOR]->(b)
WITH personIdsInPath, a, b, count(c1) AS n1
OPTIONAL MATCH (b)<-[:HAS_CREATOR]-(c2:Comment)-[:REPLY_OF]->(:Post)-[:HAS_CREATOR]->(a)
WITH personIdsInPath, a, b, n1, count(c2) AS n2
OPTIONAL MATCH (a)<-[:HAS_CREATOR]-(c3:Comment)-[:REPLY_OF]->(:Comment)-[:HAS_CREATOR]->(b)
WITH personIdsInPath, a, b, n1, n2, count(c3) AS n3
OPTIONAL MATCH (b)<-[:HAS_CREATOR]-(c4:Comment)-[:REPLY_OF]->(:Comment)-[:HAS_CREATOR]->(a)
WITH personIdsInPath, n1, n2, n3, count(c4) AS n4, a, b
RETURN personIdsInPath, sum(1.0 * (n1 + n2) + 0.5 * (n3 + n4)) AS pathWeight
ORDER BY pathWeight DESC
