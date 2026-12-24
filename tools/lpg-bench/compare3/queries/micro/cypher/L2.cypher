MATCH (a:N {id: $s})-[:T2]->(b) RETURN count(*) AS c
