// IC10 for Memgraph, changed from ../cypher/IC10.cypher: datetime() takes no
// epochMillis, so the birthday is the epoch plus a duration; a pattern is
// not an expression in a list comprehension, so the posts with a common tag
// are counted by a second OPTIONAL MATCH.
MATCH (person:Person {id: $personId})-[:KNOWS*2..2]-(friend),
      (friend)-[:IS_LOCATED_IN]->(city:City)
WHERE NOT friend = person AND NOT exists((friend)-[:KNOWS]-(person))
WITH person, city, friend,
     datetime({year: 1970, month: 1, day: 1, timezone: "UTC"}) + duration({millisecond: friend.birthday}) AS birthday
WHERE (birthday.month = $month AND birthday.day >= 21) OR
      (birthday.month = ($month % 12) + 1 AND birthday.day < 22)
WITH DISTINCT friend, city, person
OPTIONAL MATCH (friend)<-[:HAS_CREATOR]-(post:Post)
WITH friend, city, person, count(post) AS postCount
OPTIONAL MATCH (friend)<-[:HAS_CREATOR]-(common:Post)-[:HAS_TAG]->()<-[:HAS_INTEREST]-(person)
WITH friend, city, postCount, count(DISTINCT common) AS commonPostCount
RETURN friend.id AS personId,
       friend.firstName AS personFirstName,
       friend.lastName AS personLastName,
       commonPostCount - (postCount - commonPostCount) AS commonInterestScore,
       friend.gender AS personGender,
       city.name AS personCityName
ORDER BY commonInterestScore DESC, personId ASC
LIMIT 10
